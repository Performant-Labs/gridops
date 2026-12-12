# Handoff-T-green: Phase 7 - #357 share the Playwright store read-only

**Date:** 2026-12-12
**Branch:** perf/357-share-playwright-store
**Issue:** #357
**Handoff-F reviewed:** `docs/handoffs/0357-share-playwright-store/handoff-F.md`
**Handoff-T-red:** `docs/handoffs/0357-share-playwright-store/handoff-T-red.md`

## GREEN confirmation

F flagged one test as wrong. It was: the stand-in `docker start` in `tests/playwright_cache.rs` ran `cat > /dev/null` before it made Docker's mount points. Production's `feed_secret` (unchanged code, `docker.rs` 1728-1730) closes stdin and kills the child at once. The `mkdir` therefore never ran. I checked the reading against the source and agree. The test was wrong, not the production code.

**Repair (test only):** the stand-in now makes the mount points first and reads stdin last, which is the order real Docker has (mounts are set up before the container runs). I added a comment saying so. No production file was changed in this phase.

```
$ cargo test -p gridops-host-agent --locked --test playwright_cache --test playwright_prefetch
playwright_cache:    test result: ok. 14 passed; 0 failed
playwright_prefetch: test result: ok. 14 passed; 0 failed
```

**Spot-check that the tests pin behavior.** I removed `,readonly` from the mount string in `runner_args`, then ran both files. `start_mounts_each_store_entry_with_a_manifest_read_only`, `cleanup_harvests_only_complete_browsers_after_the_container_is_removed` and `cleanup_harvests_chromium_installs_with_files_only_the_job_user_could_read` failed (11 passed, 3 failed). I restored the file with `git checkout`, and production code is byte-identical to F's commit. The RED run in Phase 4 had already shown the copy tests failing on the old code.

## Tier 1 results

| Check | Result |
|---|---|
| `cargo fmt --all -- --check` | PASS |
| `cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` | PASS, no warnings |
| `cargo test --workspace --locked --no-fail-fast` | 1600 passed, 1 failed. The failure is `gridops-api` `fleet_http` `release_preflight::the_release_preflight_fails_a_token_that_cannot_operate_without_operating`, error `database is locked` (SQLite, under load). This crate is not in the diff (`git diff --stat HEAD~3 HEAD -- crates` names only the four host-agent files and the test files). Rerun alone: `cargo test -p gridops-api --locked --test fleet_http` gives 175 passed, 0 failed. This is a load flake, not caused by this change. PASS. |
| Server start / API smoke | N/A. The change is agent-only (no server, protocol or setting change), and the agent's Docker calls are covered by the stand-in integration tests. |

I ran F's commands (fmt, clippy, the two test files, the workspace run). I got the same counts, except that the one failure F reported is now fixed, and a different, unrelated `database is locked` flake showed up once in the workspace run.

## Tier 2 results

- **Coverage per criterion:** PASS (see below).
- **Test quality:** PASS. Each test names one behavior and fails for the feature assertion (shown in the RED handoff). All are at the integration tier, because only a whole Prepare, Start, Cleanup or hourly pass shows what lands on disk and in `docker create`. The count is proportionate: 4 new tests and 4 rewrites, with the one test that asserted the copy removed and no duplicates.
- **Type safety:** PASS. Clippy is clean and there are no `unsafe` or untyped casts.
- **Error handling:** PASS, one gap. A failed Docker listing returns an error from the pass and skips only the deletion (the evicted folders stay). An entry that cannot be moved aside stays in the store with no manifest (not mounted, retried next pass). No test covers that case. F disclosed it, and it only keeps bytes longer.
- **Data integrity / security:** PASS. Mounts are `readonly`, so a root job cannot change the store (shown with real Playwright in the RED handoff, as root and as `runner`). Names that reach `--mount` pass the store-name pattern, so no `,` gets in. Evicted folders are renamed, never deleted in place. A job cannot make Cleanup or the hourly pass touch `store/<name>` (see `evidence.md`, direct-child checks).
- **Real Docker check of F's one unverified assumption** (rename keeps the old source in the listing): I made a container with a read-only bind mount of `store/chromium-1`, renamed the source, and ran `docker ps -a --no-trunc --filter label=... --format '{{.Mounts}}'` on this host's Docker. It printed the original path both before and after the rename, so the match on `store/<name>` finds a renamed, still-mounted folder. (Container state was `created`; the config reports the mount in every state. The scratch folder and container are removed.)
- **Real Playwright, real path (brief req 3):** done in Phase 4 against pl-runner 1.70.4 (Playwright 1.61.0), as root and as `runner`. The install downloaded nothing, the headless launch worked, the failed `DEPENDENCIES_VALIDATED` write was harmless, and no alternative was needed. The image is no longer on this host's Docker, so I did not repeat it. Nothing in the production code that touches this path changed since.
- **Playwright e2e (JS):** N/A. This is a Rust-only change.
- **Migration:** N/A. The only layout change is a new `playwright-cache/evicted/` folder that the agent creates on demand.
- **Evidence appendix:** `evidence.md` has 8 entries copied from source. The one test change relies on `feed_secret` (already entry 1). No entry added.

## Acceptance criteria status

1. No copy at Prepare: PASS (`prepare_copies_no_browser_however_large_the_store`: under 1 MiB written with 48 MiB stored).
2. Each store entry mounted read-only, none without a manifest, own folder unchanged: PASS (`start_mounts_each_store_entry_with_a_manifest_read_only`, plus the mutation above).
3. Playwright accepts the mounted browsers: PASS (real pl-runner check, RED handoff).
4. Harvest of new revisions, mount points never harvested and never block removal: PASS (`cleanup_harvests_only_the_new_download_beside_the_mount_points`, now green; the two `cleanup_harvests_*` rewrites).
5. Eviction never breaks a running job: PASS (`an_evicted_browser_stays_readable_until_no_container_mounts_it`: same inode kept while a running or an exited container mounts it, deleted on the pass after). Also real Docker confirmation of the rename assumption above.
6. Verification stays: PASS (`the_pass_evicts_damaged_unrecorded_and_expired_browsers`, `over_the_cap_...`, unchanged).
7. Docs: read `docs/fleet-agent.md` and the doc comments in the diff. They describe the new layout, `evicted/`, and how eviction waits for mounts. PASS.
8. Everything else unchanged: PASS (setting names, GitLab, prefetch tests and cap/expiry tests are green and unchanged except as noted).

## Blocking issues

None.

## Advisory notes

- Prefetch finding A4 (a mount point for an evicted name read as a download) is fixed in `Prefetch::begin`, but no test pins it. It only affects when the next prefetch check fires.
- The unmovable-entry path in `evict` has no test.
- `gridops-api` `fleet_http` can flake with `database is locked` when the whole workspace runs at once. Not related to this story.
