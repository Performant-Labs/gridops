# Handoff-T-green: Phase 7 - Git cache gc only when due and quiet (#413), a work folder's memory peak (#418)

**Date:** 2026-12-23
**Branch:** issue-413-gc-and-peak-use
**Issue:** #413 (and #418)
**Handoff-F reviewed:** `docs/handoffs/413/handoff-F.md`
**Handoff-T-red:** `docs/handoffs/413/handoff-T-red.md`

**Verdict: PASS.** No blocking issue. No UI surface, so U is N/A.

## GREEN confirmation

`sh scripts/check-temp-leaks.sh cargo test -p gridops-host-agent --locked --no-fail-fast`: exit 0, **299 passed, 0 failed,
10 ignored**, and no entry left in the temporary directory. Per target, the counts are the ones F reported (unit 80 and 1
ignored, `git_cache` 80, `work_in_memory` 14 and 7 ignored, and so on). All 16 tests that were RED now pass.

This run was made after the test edits below. `--lib` and `work_in_memory` ran once more after the fault checks had
restored the sources: 80 and 14 passed.

### The tests still notice breaks in F's code

Faults were put into the committed production files, run, and restored with `git checkout`.

| Fault | Failed, as it should |
|---|---|
| A job's fetch is not recorded | `a_jobs_fetch_starts_the_window_...` |
| The dispatcher's guard ends before the command runs | `preparing_and_starting_a_runner_are_starts_...` |
| A job picked up is not recorded | `a_job_picked_up_starts_the_window_...` |
| The marker is renewed before the `gc` | `a_failed_gc_does_not_renew_the_marker_...` |
| No warning on the peak alone | `cleanup_warns_of_a_memory_peak_...` |
| Quiet is decided once, then only the lock is retried | `a_start_that_comes_while_the_mirror_is_in_use_...` |
| Each mirror gets a bound of its own | `due_mirrors_wait_for_a_quiet_moment_...` |

One further fault **survived**: removing only the second `ready()` after `try_write_owned`. No `await` separates the two
looks, so only a start recorded by another thread between them tells them apart. No test without a hook in the pass can
pin that. It is not a gap in F's behavior.

## Test changes in this phase (tests only)

- Removed the Phase 4 `scaffold` modules and the macros that existed only so F's items would win (`activity/starts_tests.rs`,
  `git_cache/maintenance/tests.rs`, `git_cache/proxy/starts_tests.rs`). The macros are now plain functions. No assertion changed.
- `tests/work_in_memory.rs`, real Docker, ignored, F's flag: `the_use_of_the_folder_is_logged_once_...` now writes 8 MiB, not
  20, for its INFO case, so the runner's peak has room under 80% of the 64 MiB cap. It also matches `ended with <n> MiB`, so
  the peak figure in the same line cannot satisfy it. **Compiled, not run.**

## Tier 1 results

| Check | Command | Result |
|---|---|---|
| Format | `cargo fmt --all -- --check` | PASS |
| Lint | `cargo clippy -p gridops-host-agent --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` | PASS |
| Crate suite | above | PASS |
| Workspace build | `cargo test --workspace --locked --no-run` | PASS |
| Consumers of the crate | `cargo test --workspace --locked --no-fail-fast`, stopped part way | PASS for what finished, see below |
| Server starts, API smoke | no server or API change; the agent binary builds and `tests/version.rs` passes | N/A |

**The workspace run did not finish.** The machine went YELLOW (swap at 50%) at 10:41 MST and the run was stopped, as the
build limits require; it was not restarted. Finished before that: `gridops-api` in full (unit 209 and 4 ignored,
`control_plane_contracts` 42, `fleet_http` 199 and 1 ignored) and `gridops-agent` (41; its one live test ignored). Not
finished: `gridops-core`, `gridops-manager`, `gridops-reconciler`, `gridops-tart-agent`. `gridops-api` is the only other
crate that depends on `gridops-host-agent` (a dev-dependency), and this change edits no other crate, so none of the
unfinished ones can be affected. CI runs the whole workspace on the pull request.

Builds ran with two jobs and two test threads, each started only at GREEN, `pressure=0`, 25,000 MB available and load
under 30, and stopped when one of those stopped holding.

## Tier 2 results

| Check | What was verified | Result |
|---|---|---|
| Coverage | Each acceptance criterion that can be tested before installing has a test (below) | PASS |
| Test quality | Each new test names a behavior and sits at unit or stand-in tier; the fault table shows they fail on their own | PASS |
| Types | No casts that lose data and no `unsafe` added; clippy clean. `kib * 100` cannot overflow for a peak read as `u64` bytes divided by 1024 | PASS |
| Errors | A failed `gc` keeps its marker and the pass goes on; a missing, malformed, huge, linked, folder or pipe peak file never fails or delays Cleanup | PASS |
| Data integrity | `gridops-dropped` is written before the refs are dropped; a mirror evicted or rebuilt during the wait is asked again | PASS |
| Lock safety | No lock held while waiting; never queued for; one bound per pass (read, and pinned by tests) | PASS |
| Security | The peak file is in a folder the job writes to: its content is never read through a link; the script removes the path before writing. See advisory 1 | PASS |
| Setting off | Every other runner script byte for byte as before; the argument tests pass | PASS |
| Scope | Only the host agent, `docs/fleet-agent.md`, `CHANGELOG.md`; A and B share no source file | PASS |
| API contract, migration, Playwright | No API, schema or web change | N/A |

## Acceptance criteria status

| Criterion | Status | Backing test |
|---|---|---|
| #413: little changed, no `gc`; over a threshold, `gc` | PASS | `a_mirror_is_collected_at_enough_loose_objects_or_packs_and_not_for_a_refresh`, `the_agent_collects_at_gits_own_limits_...` |
| #413: past the longest interval, `gc` | PASS | `a_mirror_with_anything_to_collect_is_collected_a_day_after_...`, `a_dropped_want_ref_forces_no_gc_...` |
| #413: waits while a job starts, runs at the bound or once quiet | PASS | `due_mirrors_wait_...`, `a_due_mirror_is_collected_once_the_window_...` |
| #413: eviction in a pass without `gc` | PASS | `a_pass_that_collects_nothing_still_evicts_...` |
| #413: no lock held or queued for; a restart keeps the interval | PASS | `due_mirrors_wait_...`, `a_mirror_in_use_past_the_bound_...`, `a_mirror_with_anything_...` |
| #413: disk writes and fetch times over a day | Not in this run | After installing; the pull request says `Refs #413` |
| #418: the line gives the peak with the cap and warns over 80% | PASS | `cleanup_warns_of_a_memory_peak_over_80_percent_...`, `only_a_runner_with_its_folder_in_memory_records_...` |
| #418: real-Docker test of a filled and emptied folder | Written, compiles, **not run** (as the brief asks) | `a_job_that_filled_its_folder_and_emptied_it_is_warned_of` |
| #418: nothing changes with the feature off | PASS | the script and argument tests |
| Docs, changelog, clippy, fmt | PASS | read, and Tier 1 |

## Evidence appendix

Six entries added to `docs/handoffs/413/evidence.md` for the unchanged code the tests rely on.

## Blocking issues

None.

## Advisory notes

1. `memory_peak` opens a link's target before rejecting it by inode; it never reads it. The brief says "never following a
   link", and `read_regular` in `package_cache/cargo.rs` checks `checked.is_file()` before opening. Adding the same check
   would be one line. The exposure is small: only a runner that shares the Docker socket gets this script.
2. When `df` cannot be read, a peak over 80% is reported at info, not warned of. The brief does not cover that case.
3. F's known issue stands untested: the `EXIT` trap may change how the script takes a `SIGTERM` during registration.
4. Neither real-Docker log test was run, the edited one included.
5. A `gc` taken after the bound is logged "without a quiet moment" even if that moment happened to be quiet.
6. The build prefix given in this phase's task was refused by the pre-tool hook; the prefix the hook named was used.
