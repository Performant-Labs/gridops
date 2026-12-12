# Handoff-S: Phase 8 - #357 share the Playwright store read-only  (spec audit)

**Date:** 2026-12-12
**Branch:** perf/357-share-playwright-store (head f2349ed)
**Issue:** #357 (epic #346)
**Brief:** `docs/handoffs/0357-share-playwright-store/brief.md`
**Handoff-T reviewed:** `handoff-T-red.md`, `handoff-T-green.md`
**Handoff-A reviewed:** `handoff-A.md` (plan review), `handoff-A-dup.md` (anti-duplication gate)
**Handoff-F reviewed:** `handoff-F.md`
**Operator-facing report:** N/A (agent-only Rust change, no visual surface)

## A precondition

Confirmed: `handoff-A.md` is PASS (eight warnings, no blocks), and `handoff-A-dup.md` is PASS (three warnings, no blocks, no fold needed).

## T precondition

Confirmed: `handoff-T-green.md` reports "Blocking issues: None". Its one workspace failure (`gridops-api` `fleet_http`, `database is locked`) is in a crate this diff does not touch, and it passed alone (175/175).

## Visual-diff-tool precondition (visual / web projects only)

N/A. The change is in `crates/gridops-host-agent` and `docs/fleet-agent.md`: no page, no UI, no rendered output. The browser-tool and visual-diff preconditions do not apply, and no visual diff or HTML report is produced.

## Spec / preview sanity check

The brief is consistent with the issue and with the code it describes. It leaves the eviction mechanism open ("e.g. rename it aside") and A's plan review closed that gap (finding 1: a distinct `evicted/` folder, since `staging/` and `removing/` are both emptied whatever is mounted). I found no source-of-truth defect, so no ADVISORY-HOLD.

## Visual diff results

N/A (non-visual).

## Spec compliance

I read the diff `f24780a..f2349ed` for `src/`, `tests/` and `docs/fleet-agent.md`. I re-ran the checks myself under the run's build env and process guard.

| # | Requirement (brief) | Compliant | How I checked it |
|---|---|---|---|
| 1 | No copy at Prepare; writes bounded by O(MB) | YES | `fill_runner_folder` and `copy_entry` are deleted. `docker.rs` Prepare now only calls `remember_image`. `prepare_copies_no_browser_however_large_the_store` (48 MiB stored, under 1 MiB written to `runners/` + `staging/`) passes. |
| 2 | One read-only bind mount per store entry with a manifest, at `/gridops-playwright/<name>`; own folder read-write unchanged; no hardlinks | YES | `PlaywrightCache::runner_args` emits `--mount type=bind,source=store/<name>,target=/gridops-playwright/<name>,readonly`, the exact string T used against real Playwright. Own folder first, entries sorted, then `PLAYWRIGHT_BROWSERS_PATH`. `mountable_entries` requires a manifest and a store-pattern name. Taken under the shared guard. `start_mounts_each_store_entry_with_a_manifest_read_only` passes (entry without a manifest is not mounted; arguments equal `runner_args`). No hardlink anywhere in the diff. |
| 3 | Playwright accepts the mounted browsers; the failed `DEPENDENCIES_VALIDATED` write is harmless | YES | Done in Phase 4 against real Playwright 1.61.0 in pl-runner:1.70.4 (stated in `handoff-T-red.md`): `npx playwright install chromium` exits 0 with `--network none`, headless launches succeed as root and as `runner`, no marker written and no error, writes into a mount fail with EROFS, store unchanged. The image has since left the host, so I could not repeat it; the mount string F emits is character-for-character the one T ran. No alternative was needed, so nothing for `decisions.md`. |
| 4 | New downloads harvested as today; Docker's empty mount points never harvested and never block removal; harvest, removal and the hourly pass never follow into a store entry | YES | `cleanup_harvests_only_the_new_download_beside_the_mount_points` passes (only `firefox-5678` harvested; `store/chromium-1228` keeps its inode, tree and manifest bytes; the runner folder is removed, mount point included). `evidence.md` entries 4-7 (harvest needs `INSTALLATION_COMPLETE` as a regular file; harvest skips a name the store has; `mounted_folder` and the leftover-folder removal take only direct children of `runners/`, which `store/<name>` is not) were checked against the unchanged source. |
| 5 | Eviction never breaks a running job | YES | `PlaywrightCache::evict` renames the entry into `evicted/<name>-<uuid>` and deletes its manifest; nothing is deleted in place. `docker::remove_unmounted_evictions` lists `docker ps -a --no-trunc --filter label=... --format {{.Mounts}}` (any state) and deletes only folders whose `store/<name>` no container names. `an_evicted_browser_stays_readable_until_no_container_mounts_it` passes: same inode kept for a running and an exited container, folders aged 3 h so `staging/`/`removing/` would have lost them, deleted on the next pass. **I re-checked F's one unproven assumption on real Docker** (see below). A finding 3 (the `docker create` to `docker start` window): the guard is now held until `feed_secret` returns, which waits for `State.Running`. |
| 6 | Verification stays | YES | `verify_and_expire` and `enforce_cap` are unchanged in logic; they now call `self.evict`. `the_pass_evicts_damaged_unrecorded_and_expired_browsers` and `over_the_cap_...` pass. Jobs cannot write the store, so the per-Prepare hash is not needed. |
| 7 | Docs and doc comments describe the new layout | YES | `docs/fleet-agent.md` rewritten for Start's read-only mounts, the job's view and `DEPENDENCIES_VALIDATED`, mount points at harvest, the "two jobs" bullet, `evicted/` in Layout, eviction waiting for mounts, "a harvest that fails", the trust paragraph, and disk use. Doc comments updated on the module, `lock`, `runner_args`, `start_args`, `mounted_folder`, `verify_and_expire`, `enforce_cap`, `with_playwright_cache`, `add_playwright_cache`, `check_playwright_cache`. I grepped `crates/` and `docs/` for `fill_runner_folder`, `copy_entry`, "Prepare copies", "verified copies": no stale reference to the Playwright copy remains (the hits left are the runner cache's own, which this story does not change). |
| 8 | Everything else unchanged | YES | No setting name, server, protocol or GitLab change in the diff. `verified_tree.rs` and `runner_cache/` are untouched (A finding 6). The only change outside the brief's list is `Prefetch::begin` counting evicted names as held (A finding 4), which keeps the prefetch behaving as it does today. The cap, the 30-day expiry, the store layout and the manifests are unchanged. |

**Real Docker check (mine, independent of T's).** I created a container with two bind mounts (an own folder and a `readonly` `store/chromium-1`), then moved `store/chromium-1` into `evicted/`. `docker ps -a --no-trunc --filter label=... --format '{{.Mounts}}'` printed `<own>,<store>/chromium-1` before and the identical line after the rename. The match on the original `store/<name>` source therefore finds a renamed, still-mounted folder. The probe container and scratch folder are removed (verified).

**My own runs** (under the run's build env and process guard):

```
cargo fmt --all -- --check                                     -> FMT-OK
cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl
                                                               -> Finished, no warnings
cargo test -p gridops-host-agent --locked --test playwright_cache --test playwright_prefetch
                                                               -> playwright_cache 14 passed, 0 failed
                                                                  playwright_prefetch 14 passed, 0 failed
```

I did not re-run the whole workspace: T's run (1600 passed, one unrelated SQLite load flake that passed alone) stands, and nothing has changed in `src/` since.

**Private names (the repo is public).** I scanned the diff `f24780a..f2349ed` and every file under `docs/handoffs/0357-share-playwright-store/` for the host's name, tailnet, address and account patterns. None. Comments and docs say "a busy host" or use generic names.

## Quality audit

| Area | Result | Notes |
|------|--------|-------|
| API consistency | N/A | No endpoint, protocol or setting changed. |
| Error handling | PASS | A failed `docker ps -a` returns an error from the pass and skips only the deletion (folders stay). An entry that cannot be moved aside stays in the store with no manifest, so no runner gets it, and the next pass retries; it logs a warning and counts 0 bytes. A failed `docker create` or `feed_secret` drops the guard and removes the folders as before. |
| UI/UX match to spec | N/A | No UI. |
| Accessibility | N/A | No UI. |
| Architecture gate | PASS | A returned PASS on the plan and on the anti-duplication gate. I found no quality issue that conflicts with either. |
| Code organization | PASS | Cache logic stays in `playwright_cache.rs` with no Docker calls; the Docker listing is in `docker.rs` and hands a plain `HashSet<PathBuf>` to the cache, as `move_stale_runner_folders_aside(&owned)` does. `runner_args` is the single decision for Start and the test oracle. No dead production code: `fill_runner_folder`, `copy_entry`, the free `evict` and `StoreEntry::remove` are gone, and the `copy_checked` import is dropped. |
| Security | PASS | Mounts are `readonly`, so a root job cannot change the store (EROFS shown on real Docker for root and for uid 1001). Only store-pattern names reach a `--mount` value, so no `,` can inject an option. A source that contains a `,` can only cause a false "still mounted", never a deletion. Cleanup and the hourly pass reach only direct children of `runners/`, so they never touch `store/<name>` or `evicted/`. Nothing is hardlinked. The trust paragraph in the doc is corrected (jobs cannot damage the store). |
| Performance | PASS | Prepare writes nothing; Start lists the store but hashes nothing; Docker is listed only when `evicted/` holds something. The one cost is that the shared Playwright guard now spans `feed_secret` (up to about 6 s), which only delays an eviction or a harvest rename, never another Start (shared side). |
| Visual regression | N/A | No visual surface. |
| Naming consistency | PASS | `evicted/`, `Eviction`, `evictions()`, `remove_unmounted_evictions`, `mounted_by_owned_containers` follow the module's existing words. |
| Test quality (`testing/test-quality.md` §7) | PASS | See below. One advisory on unexercised stand-in code. |

### Test-quality audit

- **Per test.** Each new test names one behavior and fails for the feature assertion, shown in `handoff-T-red.md` (6 of 14 and 2 of 14 failing, each with the feature message). T's mutation check (removing `,readonly` from `runner_args` fails 3 tests) shows they pin behavior and not wording. The tests sit at the integration tier, the cheapest tier that sees Prepare, Start's `docker create` arguments, Cleanup and the hourly pass together. Eviction identity is checked by (dev, inode), which is what a bind mount keeps referring to, not by a path F could have chosen differently.
- **Per suite.** 4 new tests, 4 rewrites of tests that asserted the copy, and 1 removed (`prepare_copies_only_browsers_that_match_their_manifest`, replaced). That is proportionate for a feature story. No fan-out re-proves one branch.
- **Smells checked.** No assertion-free or tautological test. No snapshot test. No coverage padding. `cleanup_harvests_only_the_new_download_beside_the_mount_points` already held on its harvest assertions before the change (T disclosed this); it earns its place by being the only test that runs Cleanup against real store mount sources and mount points, and it is RED on its first assertion.
- **Advisory (no "delete" finding that blocks).** `tests/playwright_cache.rs` `STAND_IN`, the `inspect)` branch for `id-*` ids (lines 118-146), and the module-doc sentence that says the pass reads the listing "either from `docker ps ...{{.Mounts}}` or from `docker inspect` of the ids `docker ps -a -q` lists" (lines 20-26). T wrote it so that either of F's implementation choices would pass. F chose `ps --format {{.Mounts}}`, so no test ever runs the `inspect id-*` branch, and the doc now describes a contract production does not use. It is stand-in code that cannot fail and is not a test, so I do not block on it. It is a candidate to delete in a follow-up.

## Scope check

F delivered the brief's scope and no more: the Playwright store is mounted read-only instead of copied, eviction waits for mounts, and the docs describe it. The brief's required tests are present (Prepare writes, Start mounts, harvest beside mount points, eviction while mounted) and the real-Playwright check is recorded in `handoff-T-red.md` with the image named (pl-runner:1.70.4, Playwright 1.61.0). Nothing was under-delivered.

## Verdict

PASS - all eight requirements are met, the branch is spec-compliant, quality is acceptable, and the checks I re-ran are green. Ready for O to commit and open the pull request.

## Advisory notes

Non-blocking; for O and the operator.

1. **Host measurement is still to do.** Issue #357's "Done when" says Prepare writes drop "measured on a host". This pipeline run proves the bound with a test (under 1 MiB with 48 MiB stored) and shows with real Docker and real Playwright that the mounts work. The cgroup write sample on a busy host, before and after, can only happen after the agent is deployed. Name it in the pull request as a post-merge check.
2. **Real Playwright was run once, in Phase 4.** The pl-runner image is gone from the build host, so neither T-green nor I could repeat it. The mount string has not changed since, so I do not ask for a rerun. The operator may want to confirm on the busy host after the deploy that a first job finds its browsers installed without a download.
3. **The pass summary line still says "bytes freed"** (`docker.rs` `check_playwright_cache`, the `{} bytes freed` text). The summary is shared with the runner cache. With this change, bytes of an entry evicted while a runner mounts it leave the store at once but are freed only when `evicted/` is cleaned. The per-eviction line was reworded ("bytes out of the store"); the summary was not. Cosmetic.
4. **Two paths have no test**, both disclosed by F and T: an entry that cannot be moved into `evicted/` (stays in the store without a manifest, retried next pass), and the prefetch's `evicted_names` (A finding 4, which only affects when the next prefetch check fires).
5. **Parked bytes sit outside the cap.** `evicted/` is not counted by `enforce_cap`. With a long-lived persistent runner that mounts an evicted browser, those bytes can stay for days. This is documented in `docs/fleet-agent.md` (Layout and Disk use). If it matters on a host, a count of parked entries in the pass summary would make it visible (A suggested it in finding 1).
6. **A fourth "mounts of the agent's containers" listing** should trigger a fold of `owned_environments`, `container_mounts` and `mounted_by_owned_containers` (A-dup finding 1).
