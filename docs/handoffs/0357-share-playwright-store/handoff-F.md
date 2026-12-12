# Handoff-F: Phase 6 - #357 share the Playwright store read-only

**Date:** 2026-12-12
**Branch:** perf/357-share-playwright-store (head 18e288e)
**Issue:** #357

## What was done

- `crates/gridops-host-agent/src/playwright_cache.rs`
  - `runner_args` now also mounts each store entry that has a manifest (and a store-pattern name, so no `,` can reach a `--mount` value). Each is mounted read-only at `/gridops-playwright/<name>` (`--mount type=bind,source=store/<name>,target=/gridops-playwright/<name>,readonly`), between the own folder's read-write mount and `PLAYWRIGHT_BROWSERS_PATH`, sorted by name. The new `mountable_entries` lists the store. It does not hash anything.
  - `fill_runner_folder` and `copy_entry` are removed. Prepare copies nothing.
  - Eviction is now the method `PlaywrightCache::evict`. It renames the entry into `evicted/<name>-<uuid>` and deletes its manifest. It never deletes in place. If the folder cannot be moved aside, it stays in the store with no manifest and the next pass retries. The old free `evict` and `StoreEntry::remove` are gone.
  - New `Eviction` (name, folder, source `store/<name>`), `evictions()` and `remove_unmounted_evictions(evictions, mounted)`. The last deletes each evicted folder whose source no container mounts, and logs what it deleted and how many still wait.
  - Doc comments updated: module layout (new `evicted/` folder; the runner folder is no longer filled), the `lock` field, `start_args`, `mounted_folder`, `verify_and_expire`, `enforce_cap`.
- `crates/gridops-host-agent/src/playwright_cache/prefetch.rs`: `Prefetch::begin` counts the evicted entries' names as held (new `evicted_names`). A mount point in a runner's folder for an entry evicted while mounted therefore no longer reads as a download (A finding 4).
- `crates/gridops-host-agent/src/docker.rs`
  - Prepare: no `fill_runner_folder` call. It still calls `remember_image`.
  - `start_runner`: the Playwright guard is held until `feed_secret` returns, so through `docker start` (A finding 3, option a). The runner cache's guard is still dropped right after `docker create`.
  - `check_playwright_cache` ends with the new `remove_unmounted_evictions`. It returns an error if either Docker listing failed.
  - New `mounted_by_owned_containers(sources)`: `docker ps -a --no-trunc --filter label=<agent label> --format {{.Mounts}}`. Each source is matched whole between commas.
  - Doc comments on `with_playwright_cache` and `add_playwright_cache` updated.
- `docs/fleet-agent.md` (Playwright browser cache): covers Start's read-only mounts, the job's view and `DEPENDENCIES_VALIDATED`, the mount points at harvest, the "two jobs" bullet, `evicted/` in Layout, "a harvest that fails" in place of "a copy that fails", the prefetch intro, the trust paragraph, the hourly pass (eviction waits for mounts, Start holds evictions off until its container runs, the log lines), and disk use (`evicted/` is not counted, and the browser store is no longer copied per runner).

## Design decisions

- **Where evicted entries go: a new `evicted/` folder** (A finding 1). `staging/` (2 h by mtime) and `removing/` (emptied every pass) both delete whatever is mounted. `evicted/` is under `playwright-cache/`, so the rename is atomic, and the uuid suffix means two evictions of one name cannot collide. These folders are agent-owned, so a plain `remove_tree` deletes them, with no throwaway container. They are outside `store/`, so `enforce_cap` does not count them. The docs say so.
- **The "still mounted?" listing lives in `docker.rs`** (A finding 2), as a single `docker ps -a --no-trunc --format {{.Mounts}}`. I chose this over `ps -q` plus `inspect <ids>`. That pair races with a Cleanup that removes a container in between: `inspect` would then fail and the deletion would be skipped. With `ps` there is one call and no race. `--no-trunc` is required: without it Docker cuts each name to 15 characters. Each line is wrapped as `,line,` and searched for `,<source>,`. A path that contains a comma can then only give a false "mounted", which keeps the folder longer. It can never give a deletion. Docker is listed only when `evicted/` has something in it, so the normal hourly pass makes no extra call.
- **No lock around the deletion.** Only the hourly pass evicts. The listing runs after the renames, so every container that could mount the renamed folder already exists and is listed. Any container created later mounts the store's current entry of that name, if there is one, and never an evicted folder. Matching by name can therefore only keep a folder longer, as A noted.
- **A finding 3: option (a)**, holding the Playwright guard through `feed_secret`. Option (b) would leave a mounted, evicted folder in `store/` with no manifest. That blocks a re-harvest of the same revision while it is mounted, and leaves damaged bytes in the store. Option (a) is one moved `drop`, and its cost is that an eviction waits up to the few seconds `feed_secret` takes.
- **Prepare's call is dropped, not renamed** (A finding 7). `start_args` already creates the own folder with mode 0777, so Prepare writes nothing at all.
- **The eviction log line** now says "N bytes out of the store" instead of "bytes freed", because the bytes are freed only when the folder is deleted. The pass summary line (`PassSummary`, shared with the runner cache) is unchanged.

## Reuse / extend-vs-new

I extended `PlaywrightCache` in place, as A's reuse baseline says. The read-only mounts follow `RunnerCache::archive_args` (`--mount ...,readonly`, never `-v :ro`). One function (`runner_args`) decides the mounts for both Start and the test oracle. Moving entries aside follows `verified_tree::move_stale_aside` (a uuid-suffixed rename, deletion afterwards). The Docker listing sits beside `owned_environments` in `docker.rs`, and `owned_environments` itself is unchanged because the runner cache shares it. I added no new module or type beyond the small `Eviction` record. `verified_tree.rs` is untouched, so `remove_entry` and `copy_checked` still serve the runner cache (A finding 6).

## Architecture notes for A

- Layers: the cache logic stays in `playwright_cache.rs` with no Docker calls. The Docker listing is in `docker.rs`, which passes a plain `HashSet<PathBuf>` into the cache. That is the same direction as `move_stale_runner_folders_aside(&owned)`.
- Public interface: the signature of `PlaywrightCache::runner_args` (`pub`) is unchanged, but it now reads the store directory. `fill_runner_folder` (`pub(crate)`) is removed. `Eviction`, `evictions` and `remove_unmounted_evictions` are new and `pub(crate)`.
- Lock scope: the shared Playwright guard now spans `docker create` and `feed_secret` (`docker start`), where before it ended at `docker create`. The lock order is unchanged: the runner cache's lock is taken first and is still released right after create.
- On-disk layout: there is a new `playwright-cache/evicted/` folder. Store entries and manifests are unchanged.
- No server, protocol or setting change.

## Deviations from spec / wireframe

None. The brief offered rename-aside as an example ("e.g."). I used it with A's distinct folder.

## Tier 1 self-check (incl. tests now GREEN)

All of these ran under the run's build env and process guard.

```
$ cargo fmt --all -- --check
FMT-OK
$ cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 33.89s      (no warnings)
$ cargo test -p gridops-host-agent --locked --test playwright_cache --test playwright_prefetch
playwright_cache:    test result: FAILED. 13 passed; 1 failed   (cleanup_harvests_only_the_new_download_beside_the_mount_points: stand-in defect, see below)
playwright_prefetch: test result: ok. 14 passed; 0 failed
```

The 7 other new or rewritten tests in `playwright_cache` that were RED are now GREEN: `prepare_copies_no_browser_however_large_the_store`, `start_mounts_each_store_entry_with_a_manifest_read_only`, `an_evicted_browser_stays_readable_until_no_container_mounts_it`, `cleanup_harvests_only_complete_browsers_after_the_container_is_removed`, `cleanup_harvests_chromium_installs_with_files_only_the_job_user_could_read`, and in `playwright_prefetch`, `a_newer_version_is_prefetched_and_the_next_runner_mounts_it` and `a_failed_install_stores_nothing_and_backs_off`.

**Scratch check of the one failure:** I copied the repo to `$TMPDIR` and changed only the stand-in's `start` there, so that it reads stdin after creating the mount points. In that copy, `cargo test -p gridops-host-agent --locked --test playwright_cache` gave `test result: ok. 14 passed; 0 failed`. The copy has been deleted.

**Workspace:** `cargo test --workspace --locked --no-fail-fast` ran all crates to the end: 53 `test result` lines, 1600 passed. The only failure is `cleanup_harvests_only_the_new_download_beside_the_mount_points`, counted twice: the stand-in's inner rerun of the test binary and the outer harness. Every other binary is `ok`, including `playwright_prefetch`, `runner_cache`, `docker_runtime`, `docker_gitlab`, `dispatch`, `package_cache`, `git_cache` and the `gridops_host_agent` unit tests (38 passed).

## Evidence appendix

`docs/handoffs/0357-share-playwright-store/evidence.md` (8 entries: `feed_secret` kills `docker start` after closing stdin and sets up the mounts at start; the 2 h staging and 1 h orphan rules; harvest needs the marker and skips names already stored; Cleanup's two direct-child root checks).

## Tests that look wrong (for T)

- **`cleanup_harvests_only_the_new_download_beside_the_mount_points`: the stand-in's `start` makes its mount points too late.** In `STAND_IN` (`tests/playwright_cache.rs`, the `start)` branch, line 180) it runs `cat > /dev/null` first and creates the empty mount points afterwards. Production's `feed_secret` closes the child's stdin and then immediately calls `child.start_kill()` (`docker.rs:1729-1730`, unchanged code). So `cat` returns at EOF and the stand-in is SIGKILLed before its `mkdir`. The test then fails at "the stand-in's start must leave Docker's empty mount point in the runner's folder: []". A probe reproducing that sequence (pipe stdin, write a line, wait 500 ms, close stdin, kill at once) created the folder in 0 of 20 runs. Real Docker sets up the mounts before the container runs, which `feed_secret` waits for. **Fix:** in the stand-in, create the mount points before `cat > /dev/null` (move `cat > /dev/null` to the end of the `start)` branch). With exactly that change, all 14 tests pass against this implementation. Nothing in production code can fix this without changing how `feed_secret` detaches, and that is outside this story.

## Known issues

- The rename behaviour (Docker's `ps`/`inspect` keeps reporting the old path as the source after the source is renamed) is A's assumption. T's stand-in plays it, but it was not checked on real Docker here. If Docker reported the new path instead, the match on `store/<name>` would miss it, and an evicted folder could be deleted while still mounted. The comma-joined `{{.Mounts}}` format is the one T checked on this host's Docker 29.
- An entry whose folder cannot be moved into `evicted/` (for example, `evicted/` cannot be created) stays in `store/` with no manifest. New runners do not get it, and the next pass retries. That case logs a warning and counts 0 bytes out of the store. No test covers it.

## Files changed

- `crates/gridops-host-agent/src/playwright_cache.rs`
- `crates/gridops-host-agent/src/playwright_cache/prefetch.rs`
- `crates/gridops-host-agent/src/docker.rs`
- `docs/fleet-agent.md`
