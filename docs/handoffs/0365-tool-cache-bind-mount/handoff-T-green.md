# Handoff-T-green: Phase 7 - #365 mount the tool cache read-only instead of copying it at Prepare

**Date:** 2026-12-12
**Branch:** fix/365-tool-cache-bind-mount
**Issue:** #365
**Handoff-F reviewed:** docs/handoffs/0365-tool-cache-bind-mount/handoff-F.md
**Handoff-T-red:** docs/handoffs/0365-tool-cache-bind-mount/handoff-T-red.md

## GREEN confirmation

`cargo test -p gridops-host-agent --locked --no-fail-fast`, under the run's build env and process guard, re-run by T:

```
lib 39 passed; dispatch 14 (+1); docker_gitlab 11; docker_pull 4; docker_runtime 5 (+1 +1);
git_cache 44; package_cache 17; playwright_cache 15; playwright_prefetch 15;
runner_cache 21; version 1  -- 0 failed anywhere
```

All 14 tests that were RED at Phase 4 pass (7 new, 7 rewritten). No test file needed repair: F flagged none, and T changed no test.

Spot-checks that the tests pin behavior (production mutated, then restored with `git checkout`):

- Dropping `,readonly` from the unit mount: fails the socket-runner in-crate test, `start_mounts_each_verified_unit_of_the_hosts_arch_read_only`, `a_runner_sharing_the_socket_gets_each_unit_read_only_…`, `the_pass_converts_the_old_store_…` and `cleanup_harvests_only_complete_tool_entries_…`. (Mutation 2 of the run: 17 passed, 4 failed in `runner_cache`, plus the in-crate test.)
- Disabling harvest's own "store already has it" pre-check: all 21 pass. This is an equivalent mutant, not a hole: `place_harvest` independently refuses when the target or manifest exists (`verified_tree.rs:260-270`), so the pre-check only saves a staging copy. The old-layout half of that pre-check (`folder.join(&arch)`) is likewise not pinned on its own; it is a guard against a transient duplicate. Advisory only.

## Tier 1 results

| Check | Result |
|---|---|
| `cargo build --workspace --locked` | PASS |
| `cargo fmt --all -- --check` | PASS (exit 0) |
| `cargo clippy -p gridops-host-agent --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` | PASS, clean |
| Existing tests (other binaries) | PASS, unchanged; Playwright 15/15 and prefetch 15/15 incl. pinned `evicted/<name>-<uuid>` |
| F's reported commands re-run | Same counts as F reported (lib 39, runner_cache 21, playwright_cache 15, ...). No discrepancy. |
| Server start / API smoke | N/A: agent-only change with no API or wire change; Prepare/Start/Cleanup/pass are exercised end-to-end through the stand-in `docker` CLI. |

## Tier 2 results

- **Coverage per criterion:** PASS (see the table below).
- **Test quality:** PASS. Each new test names one behavior and fails for its feature assertion (RED output in handoff-T-red.md). Tier is the cheapest that sees Prepare, Start's `docker create`, Cleanup and the pass together; one in-crate test covers the socket runner's mount points because its work folder is a fixed host path. The suite is proportionate: one Prepare-write test, one mount test per runner kind, one marker-rule test, one harvest, one eviction, one conversion. `prepare_copies_only_tool_entries_that_match_their_manifest` was removed rather than kept as a duplicate.
- **Type safety:** PASS. No `any`-style escapes; no `unwrap()` added to production paths in the changed module (the grep found none). Clippy `-D warnings` clean.
- **Error handling:** PASS. Unconvertible entries are evicted, mount-point failure drops the unit mounts as a whole (so Docker never creates a root-owned point), harvest refusals (escaping links, special files) have a test.
- **Data integrity / concurrency:** PASS by design review. `RwLock` split (shared for Start and re-hash, exclusive for eviction, conversion, harvest rename, container listing); eviction checks `still_is(path, identity)`; evicted units are deleted only when no container's mount source names them. Lock re-entrancy (A finding 14) and `verify_archives` under the shared side are not observable without timing; not pinned. Advisory.
- **Security:** PASS. Mounts are `readonly` bind mounts of exactly one unit; no hardlinks; Cleanup never takes a store unit (`cleanup_sources` direct-child rule, evidence.md); the work-folder removal does not follow into a mounted source because the mounts do not exist on the host.
- **Migration safety:** PASS. The conversion is renames on one filesystem (no bytes copied; asserted by inode in `the_pass_converts_the_old_store_into_units_without_copying`), the manifest is renamed last, a failed convert removes the half-made unit, and an old entry that cannot convert is deleted (never mounted, so safe). Conversion at agent start in `main.rs` is not pinned by a test (advisory; the pass runs the same code).
- **Real container-job check (brief):** done in Phase 4 (handoff-T-red.md) with pl-runner:1.70.4 and `@actions/tool-cache` 2.0.2, as uid 0 and 1001: clean miss then download for a stored and an unstored version in the container-job view, cache hit in the runner view, store checksum unchanged, other-arch case fails with `ENOENT … mkdir` and `cacheDir` without `find` with `EROFS … rmdir`. The stop rule did not trigger. The layout F implemented is the one that check exercised (unit mounted read-only at `<root>/<tool>/<version>` over an agent-made 0777 empty folder, marker only in the unit). T did not re-run the Docker check in this phase; no layout change since.
- **Sweep (req 10) and docs (req 11):** F lists the checked caches in decisions.md; `docs/fleet-agent.md` is rewritten for the unit layout, the other-arch case with the measured messages, and the conversion. `grep` finds no remaining reference to `fill_runner_tools`, `move_into_work_folder`, `copy_checked`, `place_runner_tool` or `evict_tool` outside handoffs. No host, tailnet or runner names were added to the docs diff.
- **Playwright e2e (`npx playwright test`):** N/A, no Node/Playwright suite in this change.
- **Evidence appendix:** F's `evidence.md` covers the unchanged-code facts. T appended two entries (`TOOL_EXPIRES_AFTER` 30 days, which the tests' 31-day mtimes rely on; `ORPHAN_AFTER` and `STAGING_STALE_AFTER`), each copied verbatim from source.

## Acceptance criteria status

| Criterion | Status | Backing test |
|---|---|---|
| Req 1: no copy at Prepare, writes O(MB) | PASS | `prepare_writes_no_tool_copy_however_large_the_store` |
| Req 2/3: read-only mounts of each verified unit at `<root>/<tool>/<version>`, marker only in the unit | PASS | `start_mounts_each_verified_unit_of_the_hosts_arch_read_only`, `a_runner_sharing_the_socket_gets_each_unit_read_only_…` |
| Req 4: empty, writable (0777) agent-made mount points, no marker on host | PASS | in-crate `a_socket_runner_gets_empty_writable_mount_points_and_no_marker_in_its_work_folder`; the non-shared test checks the 0777 folders |
| Req 5: harvest skips mount points and stored units, takes new versions, never touches the store | PASS | `harvest_skips_mount_points_and_stored_units_and_takes_a_new_version`, `cleanup_harvests_only_complete_tool_entries_…` |
| Req 6: no mount outlives its container, crash recovery on mount-point folders | PASS (by construction; plain empty folders, unchanged code); not separately pinned | none |
| Req 7: eviction never breaks a running job | PASS | `an_evicted_unit_stays_readable_until_no_container_mounts_it` |
| Req 8: hourly pass keeps verifying | PASS | `the_pass_evicts_damaged_unrecorded_unused_and_expired_entries`, `over_the_cap_…` |
| Req 9: non-shared path works, tools reach runner by mount | PASS | `start_mounts_each_verified_unit_…`, `prepare_writes_no_tool_copy_…` |
| Req 10: sweep | PASS | decisions.md (F) |
| Req 11: docs | PASS | `docs/fleet-agent.md` |
| Req 12: unchanged items; Playwright behavior | PASS | `playwright_cache` 15/15, `playwright_prefetch` 15/15 |
| Amendment: transition of today's store without copying | PASS | `the_pass_converts_the_old_store_into_units_without_copying` |
| Real container-job check | PASS | handoff-T-red.md |

## Blocking issues

None.

## Advisory notes

- Not pinned by a test: the conversion at agent start (`main.rs`), lock re-entrancy, and `verify_archives` hashing under the shared side. Same code paths as the pass for the first; the others need timing.
- Harvest's pre-check is shadowed by `place_harvest`'s own refusal (equivalent mutant); keep it, it avoids a pointless staging copy.
- The "Done when" items (cgroup write rate on a busy host, a real setup-node/setup-go hit, a real container job in production) are for the orchestrator after merge.
- No UI surface: U is N/A; ready for S.
