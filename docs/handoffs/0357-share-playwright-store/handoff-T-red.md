# Handoff-T-red: Phase 4 - #357 share the Playwright store read-only

**Date:** 2026-12-12
**Branch:** perf/357-share-playwright-store (head faeca1d)
**Brief / wireframe reviewed:** `docs/handoffs/0357-share-playwright-store/brief.md`, `handoff-A.md`. Wireframe: N/A (agent-only change).

## A precondition

Confirmed: A returned PASS on the plan (Phase 3), with eight warnings and no blocks.

## Tests authored

All tests are integration tests against the existing stand-in `docker` CLI. That is the cheapest tier that sees Prepare, Start's `docker create` arguments, Cleanup and the hourly pass together. Unit tests would have to reach `pub(crate)` internals and pin how the work is done, not what it does.

**New tests in `crates/gridops-host-agent/tests/playwright_cache.rs`:**

| Test | Pins | Why this tier |
|---|---|---|
| `prepare_copies_no_browser_however_large_the_store` (l.1011) | Req 1. The store holds 48 MiB of browsers (3 × 16 MiB, harvested). One GitHub Prepare leaves **< 1 MiB** of file contents in `runners/` + `staging/`. | Only a whole Prepare through `DockerRuntime::call` shows what lands on disk. |
| `start_mounts_each_store_entry_with_a_manifest_read_only` (l.1058) | Req 2. The store has two harvested entries and one hand-written entry with **no manifest** (`webkit-2100`). Each entry with a manifest gets exactly one `--mount type=bind,source=store/<name>,target=/gridops-playwright/<name>` with `readonly`. Its source exists at create and holds `INSTALLATION_COMPLETE`. `webkit-2100` appears nowhere in the arguments. The own folder is still one read-write bind at `/gridops-playwright`, there is exactly one `PLAYWRIGHT_BROWSERS_PATH=/gridops-playwright`, there is no `-v`, and the Playwright pairs equal `runner_args(environment)` (A finding 5). | Checks the real `docker create` arguments. |
| `cleanup_harvests_only_the_new_download_beside_the_mount_points` (l.1514) | Req 4 + A finding 8. Start mounts `store/chromium-1228`, and the stand-in's `start` leaves Docker's empty mount point (mode 0555) in the runner folder. The job downloads `firefox-5678`. Cleanup's `inspect` lists the store source. After Cleanup: only `firefox-5678` is harvested; `store/chromium-1228` keeps the **same inode, the same tree and the same manifest bytes**; the runner folder is gone, mount point included. | Full Start→Cleanup life. |
| `an_evicted_browser_stays_readable_until_no_container_mounts_it` (l.1590) | Req 5 + A findings 1, 2, 3. Two entries expire (manifest 31 days old). Their folders' mtimes are set to 3 h ago, so parking them in `staging/` (2 h) or `removing/` would lose them. One is mounted by a **running** container, the other by an **exited** one (`mounts/<env>` with `store/<name>`, the original source). After pass 1: each manifest is gone; a folder with the **same (dev, inode)** still exists somewhere under `playwright-cache/`, with an identical tree; a new Start mounts neither. After pass 2, with no containers, no file under `playwright-cache/` still has their contents. Both of A's finding-3 options pass this test: parking the entry aside, or dropping only its manifest while it is mounted. | The hourly pass through `docker::check_playwright_cache`. Identity by inode is exactly what a bind mount keeps referring to. |

**Rewritten existing tests.** I changed only the part that asserted the copy (brief: "rewrite only the ones that assert the copy"):

- `prepare_copies_only_browsers_that_match_their_manifest`: **removed**. The two new Prepare and Start tests above replace it. Its damaged-entry case now belongs to the hourly pass, which `the_pass_evicts_damaged_unrecorded_and_expired_browsers` already covers unchanged.
- `cleanup_harvests_only_complete_browsers_after_the_container_is_removed` and `cleanup_harvests_chromium_installs_with_files_only_the_job_user_could_read`: the tail no longer says "the next Prepare copies each". It now says "the hourly pass keeps each (manifest verifies) and the next Start mounts each read-only from `store/<name>`".
- `a_failed_start_removes_the_playwright_folder`: dropped "Prepare must fill the runner's folder". It now also asserts the store entry survives the failed Start. This test passes on current code, as expected: it is a rewrite, not a new RED.
- `tests/playwright_prefetch.rs`: `a_newer_version_is_prefetched_and_the_next_prepare_copies_it` is renamed `..._and_the_next_runner_mounts_it`. It checks the prefetched install in `store/chromium-1229` itself, then that the next Start mounts it read-only. `a_failed_install_stores_nothing_and_backs_off` now checks that the runner gets exactly `STORE_1228` mounted read-only, not that it finds `STORE_1228` copied into its folder.

**Stand-in changes** (`tests/playwright_cache.rs` `STAND_IN`). I ran them directly against crafted inputs, outside cargo, and each answered correctly:

- `start` now creates, as Docker does, an empty mount point (mode 0555) in a mount's source for each `--mount` nested under its target.
- The hourly pass's new mounted-entries listing is answered from `mounts/<environment>`. The stand-in accepts either form:
  - `docker ps -a --no-trunc --format` with `{{.Mounts}}`, comma-joined, as real Docker 29 prints it (checked on this host);
  - `docker inspect` of the `id-<env>` ids that `ps -aq` lists, with `{{range .Mounts}}{{.Source}}`, `{{.Config.Image}}` + range, `{{json .Mounts}}`, or no format (full JSON).

  The contract is written in the test file's module doc. **For F:** list every container of the agent in any state (`ps -a` with the label), and match the original source `store/<name>`.

## RED confirmation

The commands ran under the run's build env and process guard:
`cargo test -p gridops-host-agent --locked --test playwright_cache` and `... --test playwright_prefetch`.
`cargo clippy -p gridops-host-agent --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` is clean, and `cargo fmt --all -- --check` is clean.

`playwright_cache`: **8 passed; 6 failed**. Every failure is the feature assertion; none is a compile, setup or stand-in error:

```
prepare_copies_no_browser_however_large_the_store:
  Error: Prepare wrote 50331725 bytes into runners/ and staging/ with 50333015 bytes of browsers in the store: it must copy none of them (runner folder: ["chromium-1228", "chromium_headless_shell-1228", "firefox-5678"])
start_mounts_each_store_entry_with_a_manifest_read_only:
  Error: Start must mount exactly the store entries that have a manifest (["chromium-1228", "chromium_headless_shell-1228"]; webkit-2100 has none) under /gridops-playwright/: [... "--mount", "type=bind,source=<state>/playwright-cache/runners/<env>,target=/gridops-playwright", "-e", "PLAYWRIGHT_BROWSERS_PATH=/gridops-playwright", ...]
cleanup_harvests_only_the_new_download_beside_the_mount_points:
  Error: Start must mount the store's chromium-1228 into the runner, so its container's mounts name <state>/playwright-cache/store/chromium-1228: registry.example/pl-runner:pinned
an_evicted_browser_stays_readable_until_no_container_mounts_it:
  Error: chromium-1228 was evicted while a container mounts it: its folder must stay (moved aside, never deleted or copied) until no container does; left: []
cleanup_harvests_only_complete_browsers_after_the_container_is_removed:
  Error: the next runner must get chromium-1228 mounted read-only: {}
cleanup_harvests_chromium_installs_with_files_only_the_job_user_could_read:
  Error: the next runner must get chromium-1243 mounted read-only: {}
```

`playwright_prefetch`: **12 passed; 2 failed**, both on the mount:

```
a_newer_version_is_prefetched_and_the_next_runner_mounts_it:
  Error: the next runner must get the prefetched chromium-1229 mounted read-only from <state>/playwright-cache/store/chromium-1229: {}
a_failed_install_stores_nothing_and_backs_off:
  Error: the runner must get the store as it was, each entry mounted read-only: {}
```

Note on the harvest test: its harvest assertions (the empty mount point is not harvested, the store entry is untouched, the folder is removed) already hold on current code. They guard req 4 against regression. The test is RED at its first assertion, that Start mounts the entry, and it is the only test that runs the harvest against real mount sources and mount points.

### Real Playwright, real path (brief req 3)

**Image:** pl-runner:1.70.4, present locally on the build host. It ships Playwright 1.61.0 (`@playwright/test`, global) and chromium-1228, chromium_headless_shell-1228 and ffmpeg-1011 in `/ms-playwright`. The probe was not a mock:

1. `docker cp` the three browser folders from the image into a host "store" folder owned by the agent's user, and delete `DEPENDENCIES_VALIDATED` from each, as harvest does.
2. For each job user (`root`, then `runner`), give the job its **own** fresh writable folder (mode 0777) and run:
   ```
   docker run --rm --network none --user <user> --entrypoint bash \
     --mount type=bind,source=<own>,target=/gridops-playwright \
     --mount type=bind,source=<store>/chromium-1228,target=/gridops-playwright/chromium-1228,readonly \
     --mount type=bind,source=<store>/chromium_headless_shell-1228,target=/gridops-playwright/chromium_headless_shell-1228,readonly \
     --mount type=bind,source=<store>/ffmpeg-1011,target=/gridops-playwright/ffmpeg-1011,readonly \
     -e PLAYWRIGHT_BROWSERS_PATH=/gridops-playwright -e NODE_PATH=/usr/lib/node_modules pl-runner:1.70.4 -c '
       npx playwright install chromium; echo install-exit=$?
       node -e "<chromium.launch({headless:true}) -> newPage -> setContent -> title -> close>"   # default, then channel=chromium
       touch /gridops-playwright/chromium-1228/INSTALLATION_COMPLETE; rm -rf /gridops-playwright/chromium-1228/chrome-linux64'
   ```
   `--network none` means any download attempt would fail.

Output, identical for `root` (uid 0) and `runner` (uid 1001):

```
Version 1.61.0
-- npx playwright install chromium (network none: any download would fail)
install-exit=0
-- headless launch, channel=default (chromium_headless_shell)
launched 149.0.7827.55 title=mounted-ok
launch-exit=0
-- headless launch, channel=chromium
launched 149.0.7827.55 title=mounted-ok
launch-exit=0
-- headless shell entry after:
-rwxr-xr-x 1 runner 1001   0 Aug 14 21:51 INSTALLATION_COMPLETE        (no DEPENDENCIES_VALIDATED written; no error)
-- write attempts into a mounted entry:
touch: cannot touch '/gridops-playwright/chromium-1228/INSTALLATION_COMPLETE': Read-only file system
rm: cannot remove '.../chrome-linux64/vk_swiftshader_icd.json': Read-only file system
entry intact after rm -rf
== store unchanged on the host: yes
== own folder of the root job on the host:
drwxr-xr-x 2 root   root    60 .links
drwxr-xr-x 2 root   root    40 chromium-1228                (empty mount point)
drwxr-xr-x 2 root   root    40 chromium_headless_shell-1228 (empty mount point)
drwxr-xr-x 2 root   root    40 ffmpeg-1011                  (empty mount point)
== the agent user removes the mount points Docker left:
removed chromium-1228 / removed chromium_headless_shell-1228 / removed ffmpeg-1011
```

Conclusions for F:

- Playwright treats read-only mounted browsers as installed. `install` downloads nothing and both headless launches succeed.
- The failed `DEPENDENCIES_VALIDATED` write is harmless: no marker, no error. Playwright simply re-checks host dependencies at each launch.
- The mounts are read-only even for root.
- The host sees only empty, root-owned 0755 mount points in the runner folder (A's `rprivate` assumption holds), and the agent's user can `rmdir` them.
- **No alternative is needed for req 3.**

Side note, outside this change: my first attempt shared one own folder between the root job and the runner job. The root job's root-owned `.links/` (Playwright's own registry folder, in the writable own folder) then made the runner job's `install` fail with EACCES. That is today's behaviour for any folder written by two users. It does not happen with one runner per folder, and the read-only mounts play no part in it.

## Ready for F

Confirmed: the RED is valid. 8 new or rewritten tests fail, each on the feature assertion. F may implement against them.

Notes for F:

- `tests/playwright_cache.rs` module doc and `STAND_IN` doc state the mount-listing contract.
- A finding 4 (the prefetch sighting the mount point of a parked entry) is **not** pinned by a test. It is F's call under req 8.
- Phase 6 must add `evidence.md` entries for the unchanged-code facts these tests rely on, among them `verified_tree::STAGING_STALE_AFTER` = 2 h, `ORPHAN_AFTER` = 1 h, and `remove_stale_staging` keying on folder mtime.
