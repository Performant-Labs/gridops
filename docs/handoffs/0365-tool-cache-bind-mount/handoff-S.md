# Handoff-S: Phase 8 - #365 mount the tool cache read-only instead of copying it at Prepare

**Date:** 2026-12-12
**Branch:** fix/365-tool-cache-bind-mount
**Issue:** #365
**Handoff-T reviewed:** docs/handoffs/0365-tool-cache-bind-mount/handoff-T-green.md (and handoff-T-red.md)
**Handoff-A reviewed:** docs/handoffs/0365-tool-cache-bind-mount/handoff-A.md (plan review, rounds 1 and 2) and handoff-A-dup.md
**Handoff-F reviewed:** docs/handoffs/0365-tool-cache-bind-mount/handoff-F.md
**Operator-facing report:** N/A (agent-only change, no visual surface)

## A precondition

Confirmed. A returned PASS on the amended plan (round 2, warnings 10-14, no blocks) and PASS on the anti-duplication gate (handoff-A-dup.md: no parallel path; the old copy path is removed, not kept beside the new one).

## T precondition

Confirmed. handoff-T-green.md reports "Blocking issues: None". Tier 1 and Tier 2 passed.

## Visual-diff-tool precondition

N/A. The change is in the host agent and its docs only. There is no UI, so no browser, no pixel diff and no HTML report.

## Preview / spec sanity check

No defect in the source of truth. The brief, with O's amendment, is internally consistent. The amendment settled the one real problem A found in round 1: the mount unit must be the same folder that verification gates and eviction renames. Nothing in it contradicts a standard convention. No ADVISORY-HOLD.

## Visual diff results

N/A (not a visual project).

## Spec compliance

I read the diff from the issue base (8c56710) to HEAD: `runner_cache/mod.rs`, `verified_tree.rs`, `playwright_cache.rs`, `docker.rs`, `probe.rs`, `main.rs`, `docs/fleet-agent.md` and the tests. I re-ran the full `gridops-host-agent` suite under the run's build env: every binary is green (lib 39, runner_cache 21, playwright_cache 15, playwright_prefetch 15, git_cache 44, package_cache 17, docker_gitlab 11, docker_pull 4, dispatch 14+1, docker_runtime 5+1+1, version 1; 0 failed). `git status` is clean after the run.

| Requirement | Compliant | What I checked |
|---|---|---|
| 1. No copy or hash at Prepare | YES | `docker.rs` `prepare` no longer touches the runner cache (the `fill_runner_tools` call is gone; `fill_runner_tools`, `place_runner_tool`, `move_into_work_folder`, `evict_tool` and `verified_tree::copy_checked` are deleted, and `grep` finds none left outside handoffs). `prepare_writes_no_tool_copy_however_large_the_store` holds a 36 MiB store and asserts under 1 MiB written. |
| 2. Read-only mounts at Start | YES | `mount_args(Mount::Units)` writes `--mount type=bind,source=<unit>,target=<root>/<tool>/<version>,readonly`, sorted, only for units with a manifest, a `plain_name` tool and version, and the host's arch (`probe::architecture_name()`). For a socket runner `<root>` is `<work>/_tool`; otherwise the own folder is mounted read-write first at `/gridops-runner-cache/tools`, then the units. Env vars are unchanged (pinned). |
| 3. Marker only where the tool files are | YES | The unit holds `<arch>/` and `<arch>.complete`; the mount point on the host is an empty folder. Choice and reason are in decisions.md (F's Phase 6 entry and the amendment). Pinned by the in-crate test (host view of `<work>/_tool` holds only empty folders, no file anywhere) and the Start test (own folder listing at create). |
| 4. Empty mount points harmless | YES | `make_mount_points` uses `tree::shared_folder` (0777) for `<root>/`, `<tool>/`, `<tool>/<version>/` before `docker create`; if any fails the units part is dropped whole, so Docker never makes one as root. `<work>/_tool/` and `<tool>/` stay writable. I re-checked this on real Docker (below). |
| 5. Harvest and removal never touch the store | YES | `harvest` skips a job's `<arch>` when the store has the unit, its manifest, or an old-layout `<arch>/`, skips any `<arch>` ending in `.unit`, and an empty mount point has no marker so `complete_entries` never returns it. `cleanup_sources` is unchanged (direct-child rule), so a store path is never a Cleanup root. Pinned by `harvest_skips_mount_points_and_stored_units_and_takes_a_new_version` and the rewritten cleanup test (a stored unit keeps its inode, mode, tree and manifest). |
| 6. No mount outlives its container; crash recovery | YES (by construction) | Docker drops the mounts with the container. Mount points are plain empty folders removed with the work folder; recovery code is unchanged. Not separately pinned by a test (T lists this). |
| 7. Eviction never breaks a running job | YES | `evict` renames the whole unit into `evicted/<tool>/<version>/<arch>.unit-<id>` and deletes only the manifest; `check_runner_cache` lists `evictions()` first, then the containers' mount sources, and deletes only the unmounted ones. Pinned by `an_evicted_unit_stays_readable_until_no_container_mounts_it`, which finds the unit by inode and names the source path the container mounts. I confirmed on real Docker that `docker ps -a --no-trunc --format '{{.Mounts}}'` reports the unit's configured source path and keeps reporting it after the folder is renamed aside. |
| 8. Verification stays | YES | The pass re-hashes every unit (`verify_unit`: exact shape, then `verify_entry` against the manifest) under the shared lock and evicts mismatches, unrecorded, expired (30 days) and over-cap units. Per-Prepare hashing is gone, as the brief says. |
| 9. Non-shared path works | YES | Same code path (`args`). `start_mounts_each_verified_unit_of_the_hosts_arch_read_only` covers the non-shared Start; the Prepare test covers the non-shared Prepare. |
| 10. Sweep | YES | decisions.md lists what was checked. I read `prepare`: only the externals cache (once per image, returns early when it exists) and Playwright's `remember_image` (no copy since #357) remain. The package and git caches add folders and variables at Start only. The roughly 85 MB runner-root copy is made by the container's own start script, not by Prepare, and is outside this brief. |
| 11. Docs | YES | `docs/fleet-agent.md`: *Tools* rewritten (unit layout, read-only mounts, mount points, container-job miss, other-arch case with the measured `ENOENT ... mkdir` and `EROFS ... rmdir` messages, harvest, conversion), the socket section, "a mount point it cannot make", integrity, the pass, disk use and worst-case lines. `RunnerCache`'s module and lock doc comments describe the new layout. No host, tailnet or runner names were added. |
| 12. Unchanged items | YES | Setting names, GitLab runners (`add_runner_cache` is only on the GitHub Start path), cap (`actions/` plus `tools/store/`), 30-day expiry (`TOOL_EXPIRES_AFTER`) and the action-archive cache. Playwright's behavior, log lines and on-disk `evicted/<name>-<uuid>` are unchanged: `playwright_cache` 15/15 and `playwright_prefetch` 15/15. |

**Amendment items**

| Item | Compliant | Notes |
|---|---|---|
| Unit (B): `<arch>.unit/` with `<arch>/` and `<arch>.complete`; manifest `<arch>.unit.sha256` beside it | YES | `StoreEntry`, `sweep_orphans`, `entry_bytes` and `place_harvest` keep their shape (A finding 10). |
| Transition: in-place conversion by rename, no copy, an unconvertible entry evicted | YES | `convert_old_entries` runs at agent start (`main.rs`, before the first wait, A finding 13) and at the start of each pass; manifest renamed last, mtime preserved so expiry carries over. `the_pass_converts_the_old_store_into_units_without_copying` asserts the same inodes and that the manifest survives two full passes. |
| Harvest builds units, skips stored units, never takes an empty mount point | YES | `stage_unit` wraps the staged entry; `place_harvest` is unchanged and shared. |
| Other-arch case accepted, documented, in T's real check | YES | Documented with the measured messages; in handoff-T-red.md. |
| Reuse: eviction moved into `verified_tree`, both caches use it | YES | `Eviction`, `move_aside`, `evictions(store, evicted, depth)`, `remove_unmounted` in `verified_tree`; `docker::mounted_evictions(&[Eviction])` serves both passes; `mounted_by_owned_containers` reused unchanged; `runner_cache/` holds only thin wrappers for its own log lines. |
| Lock: `RwLock`; Start and re-hash shared; eviction, conversion, harvest rename and container listing exclusive; guard dropped after `feed_secret` | YES | `docker.rs` drops both guards after `feed_secret`, in the lock order the comment names. `verify_archives` still runs before Start's shared guard (A finding 14) and now hashes under the shared side and deletes under the exclusive side only if `still_is`. I found no nested acquisition of the lock in the Start path. |
| A findings 4-7, 9 | YES | One mount decision (`args`) for `runner_args` and `start_args`; mount points made in `RunnerCache`; `copy_checked` removed; `store/` and `evicted/` in no Cleanup root list; stale comments and docs updated. |

**Independent real-Docker check (S, headless, `pl-runner:1.70.4` present locally, x86_64).** T did the full toolkit check in Phase 4. Because the stop rule is the brief's gate, I re-confirmed the mount semantics on the layout F implemented, using the exact `--mount type=bind,source=<unit>,target=<work>/_tool/node/<version>,readonly` form over agent-style 0777 empty mount points, as uid 0 and uid 1001, `--network none`. I did not re-run the toolkit itself.

- Host view of `<work>/_tool` before any container: only the empty folders; 0 `.complete` files.
- Runner view (work folder at its own path, unit mounted): `x64` and `x64.complete` visible, marker test hits. `touch` in the unit fails with "Read-only file system" for both uids; `rm -rf` of the unit's files fails the same way; a new version folder next to it can be added. The unit's files were unchanged afterwards.
- Container-job view (host work folder and `_tool` only, no nested mounts): the mount point lists no entries, no marker (clean miss), and both uids can create `x64/` and `x64.complete` in it (the download). The unit was unchanged afterwards.
- `docker ps -a --no-trunc --format '{{.Mounts}}'` names the unit's source path, before and after the folder is renamed aside.

The stop rule does not trigger.

## Test-quality audit (`testing/test-quality.md` section 7)

| Test | Names one behavior | Fails in isolation, for the right reason | Cheapest tier, non-duplicative | Behavioral |
|---|---|---|---|---|
| `prepare_writes_no_tool_copy_however_large_the_store` | yes (bytes written by Prepare) | yes (RED: 37 MB written) | yes | yes (bytes on disk) |
| `start_mounts_each_verified_unit_of_the_hosts_arch_read_only` | mostly (see advisory 1) | yes, each assertion on its own feature | yes | yes (arguments Docker gets, listings at create) |
| `a_runner_sharing_the_socket_gets_each_unit_read_only_in_its_work_folder_and_no_second_tool_cache` | yes | yes | yes | yes |
| in-crate `a_socket_runner_gets_empty_writable_mount_points_and_no_marker_in_its_work_folder` | yes (marker rule on disk) | yes | yes (a fixed host path forces in-crate) | yes; its mount-list half overlaps the test above (advisory 2) |
| `harvest_skips_mount_points_and_stored_units_and_takes_a_new_version` | yes | yes | yes | yes (inode, tree, manifest bytes) |
| `an_evicted_unit_stays_readable_until_no_container_mounts_it` | yes | yes (identity by inode and mounted source path) | yes | yes |
| `the_pass_converts_the_old_store_into_units_without_copying` | yes | yes (same inodes; manifest kept across two passes; damaged entry evicted) | yes | yes |
| 7 rewritten tests | follow the new layout through the helpers | yes | yes | yes |

- **Proportionality:** PASS. One test per new behavior; `prepare_copies_only_tool_entries_that_match_their_manifest` was removed rather than kept as a duplicate (its damaged-entry case belongs to the pass test that already covers it). No snapshot, tautology, coverage-padding or wall-clock smell: mtimes are set explicitly.
- **No "delete or merge" finding is blocking.** Two trims are noted as advisory below.

## Quality audit

| Area | Result | Notes |
|------|--------|-------|
| API consistency | N/A | No API or wire change. |
| Error handling | PASS | A mount point that cannot be made drops the unit mounts as a whole; a unit that cannot be moved aside stays with no manifest and is retried; an unconvertible old entry is removed (never mounted, so safe); harvest refusals are logged and tested. |
| UI/UX match to spec | N/A | |
| Accessibility | N/A | |
| Architecture gate | PASS | A: PASS (plan) and PASS (anti-duplication). No quality finding conflicts with A. |
| Code organization | PASS | `RunnerCache` extended in place; one eviction implementation in the shared seam; one arch-name mapping in `probe`. The lock's contract is documented on the field. |
| Security | PASS | Read-only `--mount` bind of exactly one unit, `readonly` holds for root; no hardlinks; `plain_name` keeps `,` out of `--mount` values; the store is never a Cleanup root; harvest still refuses absolute or escaping links and special files; a container job's download of a stored version is never stored. |
| Performance | PASS | Prepare's tool writes go from about 1.1 GB to none; Start lists and creates a few folders. The pass's exclusive steps wait for in-flight `docker start`s, one entry at a time, the trade-off #357 made (F's known issue). |
| Visual regression | N/A | |
| Naming consistency | PASS | `.unit`, `.complete`, `evicted/`, "mount point" are used the same way in code, tests and docs. |
| Test quality (section 7) | PASS | See the audit above; two advisory trims. |

## Scope check

F delivered the scope: the copy is gone, units are mounted read-only, harvest and eviction follow the unit, the store converts in place, and docs match. The `verified_tree`/Playwright change is the planned refactor-to-extend the amendment asked for, with Playwright's behavior and tests unchanged. `main.rs` gained one call at agent start, as A finding 13 asked. No GitLab, setting-name, cap, expiry or action-archive change. No over-delivery. The brief's "Done when" items (cgroup write rate on a busy host, a real setup-node or setup-go hit, a real container job in production, a Playwright job downloading nothing) are explicitly the orchestrator's after merge and were not claimed.

## Verdict

PASS. All acceptance criteria are met and spec-compliant, quality is acceptable, the suite is green on a re-run, and the real-Docker mount semantics hold on the layout F built. Ready for O to commit.

## Advisory notes

Non-blocking. None needs a rework cycle.

1. **One long multi-concern test.** `start_mounts_each_verified_unit_of_the_hosts_arch_read_only` (about 160 lines) checks the mount list, other-arch exclusion, harvest of the other arch, the own folder's mode and order, the variables, the listings at create, the 0777 modes and equality with `runner_args`. Each assertion carries its own message and fails for its own reason, and it needs only one Start through the stand-in, so I left it. Split it if it grows.
2. **A small overlap to trim.** The in-crate socket test's mount-list assertion (`tests.rs` lines 190-216) re-proves what `a_runner_sharing_the_socket_gets_each_unit_read_only_...` pins through the same `RunnerCache::args`. The in-crate test's own value is the on-disk marker and mode rule. The two use different entry points (`runner_args`, `start_args`), so I did not call it a duplicate signal.
3. **Docs intro is slightly stronger than the behavior.** `docs/fleet-agent.md`'s runner cache intro says "A job never runs on unverified content". With per-Prepare hashing dropped (req 8), a unit damaged on disk is verified at the next hourly pass, as the *Integrity and trust* section says. Consider softening the intro to "verified when stored and every hour".
4. **CHANGELOG.** The Unreleased runner-cache entry still says runners "get verified copies of stored tools in their own `RUNNER_TOOL_CACHE`". The changelog is written in the release PR (`docs/releasing.md`), and #357 left the Playwright entry the same way, so I did not hold it. Fix it in the release PR.
5. **T's real check is condensed.** handoff-T-red.md records the commands with elisions and does not commit the probe script. My independent mount check above covers the layout, but the toolkit run itself is reproducible only from T's description.
6. **Not pinned by a test (T lists these):** the conversion at agent start in `main.rs` (the pass runs the same code), lock re-entrancy, `verify_archives` hashing under the shared side, and req 6's crash recovery with mount-point folders.
7. **After merge, the orchestrator verifies:** the agent cgroup's write rate over several Prepares (under 5 MB/s), a real `setup-node` or `setup-go` hit, a job adding a new version, no leftover mount-point folders, a real container job for a stored and an unstored version, and a Playwright job that downloads nothing.
