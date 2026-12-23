# Handoff-T-green: Phase 7 - Start the oldest waiting run first, with runners registered for one run

**Date:** 2026-12-23
**Branch:** issue-409-oldest-run-first
**Issue:** #409
**Handoff-F reviewed:** `docs/handoffs/0409-oldest-run-first/handoff-F.md` (round 3, after R's REWORK)
**Handoff-T-red:** `docs/handoffs/0409-oldest-run-first/handoff-T-red.md`

**Verdict: PASS.** Third round. R's two blocking findings are fixed and now have tests that fail without the fix, the
suite is green apart from the known socket-path failures under the leak check (they pass without it), and no blocking
Tier 2 issue remains. No UI surface, so U is N/A: ready for S.

## Tests added in this round

F flagged no test as wrong. These are the tests F asked for, and two for required cases that had none. No production
code changed.

| Test | Pins | Tier | Fails without |
|---|---|---|---|
| `a_pool_lowered_below_its_runners_starts_none_over_the_new_maximum` | R1: a maximum of 0, 1 or 2 is never exceeded, then the run has every place | reconciler pass | Round 3: `max 0, pass 1: {Some(100): 3}` |
| `a_full_pool_records_an_autoscale_once_and_not_on_every_pass` | R2: one audit and event in a full pool over six passes, none without a plain job | reconciler pass | Round 3: two of each after pass 2 |
| `a_pool_reconcile_starts_no_plain_runner_in_a_per_run_runners_place` | R6: the API's `reconcile` replaces no per-run runner with a plain one and stays within the maximum | API | Round 3: `"provisioned":1` |
| `the_run_page_promises_no_manual_pool_runner_to_a_per_run_job` | R5: the run page's text for a manual pool | API | Round 3: "waits for one of the pool's 1 runner to be free" |
| `the_count_and_the_clean_up_scan_neither_runners_nor_workflow_jobs` (tightened) | R7: a per-run runner's job check searches its run's jobs | core | Round 3: the plan walks the open jobs |
| `a_machines_runner_counts_for_the_run_on_the_built_in_host_too` | R8, "several hosts": the count is per run across a machine and the built-in host | reconciler pass | Fleet runners left out of the count: a second runner for one job |
| `a_draining_pool_removes_only_the_per_run_runners_no_job_was_given_to` | A paused pool, and the built-in host once off, remove idle per-run runners and keep one a job names | reconciler pass | The drain condition off: `paused: still online` |

"Round 3" means the three production files were set back to `fa5587f` for that run. For the last two, F's code was
faulted by hand. The files were restored each time, and `git status` showed test files only.

`evidence.md`: two entries added (the host-off retirement rule, and how the API's `reconcile` treats a container the
manager does not list).

## GREEN confirmation

| Command | Result |
|---|---|
| `cargo test -p gridops-core -p gridops-reconciler -p gridops-api --locked --no-fail-fast` | 1332 passed, 0 failed, 8 ignored (F's 1326 and the 6 new tests) |
| `sh scripts/check-temp-leaks.sh cargo test --workspace --locked --no-fail-fast` | 1770 passed, 14 failed, 11 ignored; no temporary entries left |
| `cargo test -p gridops-manager --locked --no-fail-fast` | 117 passed, 0 failed |

As in round 2, the 14 failures are all in `gridops-manager`, which #409 does not change: under the leak check this
run's temporary directory makes their socket paths too long (`SUN_LEN`). Without the wrapper they pass.

## Tier 1 results

| Check | Command | Result |
|---|---|---|
| Format | `cargo fmt --all -- --check` | PASS |
| Lint | `cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` | PASS |
| Tests | above | PASS |
| Server starts, real run | `python3 -I docs/handoffs/0409-oldest-run-first/local-run.py <gridops-api> <gridops-reconciler>`, all six scenarios, round 3 build | PASS: 23 runners, 0 problems |
| OpenAPI file parses | `jq -e . docs/openapi/gridops-v1.json` | PASS |

F did not repeat the local run after round 3; this is that run.

**Not run:** the web job and `redocly lint` (no `node_modules`). #409 changes no web source, and its only OpenAPI
change is to descriptions. CI runs them.

## Tier 2 results

| Check | Method | Result |
|---|---|---|
| Coverage of the brief's test list | Read against the tests | PASS, gaps under Advisory |
| Test quality and proportion | One behaviour per test; each new one seen failing without it | PASS |
| Runner inserts | The API's `provision` statement still has the `WHERE EXISTS` guard and the 409, names no run, with its test | PASS |
| Each pool keeps its maximum | The round 3 pass and `reconcile`, and their tests | PASS |
| No rows written for nothing in a full pool | The autoscale test | PASS |
| Query plans | The plan tests | PASS |

## Acceptance criteria status

| Criterion | Status | Backed by |
|---|---|---|
| No job starts while an older run has one waiting without a runner | PASS | `the_run_that_has_waited_longest_gets_all_its_runners_first`, local run `order` |
| Cancelling a run frees its idle runners' slots | PASS | `a_cancelled_runs_idle_runner_makes_room_for_the_next_run`, local run `cancelled` |
| A runner that has accepted a job is never removed | PASS | `only_a_runner_no_job_was_given_to_is_removed_when_a_runs_jobs_are_taken`, the make-room and draining tests |
| Without per-run labels, behaviour is as before | PASS | `a_queue_without_per_run_labels_is_served_as_before_whatever_the_setting` |
| Label contract: only the run's label, own run id only | PASS | registration tests, the label table through both matchers |
| Merge queue and priority window; a faked branch gains nothing | PASS | `merge_queue_runs_and_long_waits_go_before_other_runs` |
| Count per run across pools, hosts and passes | PASS | the mixed-pools, cross-host, two-pass and retry tests |
| Each pool keeps its maximum | PASS | the lowered-maximum and `reconcile` tests |
| #402's guard holds | PASS | the pool-being-deleted tests and the fleet statement test |
| Measurement repeated on real runs | Not testable before a deploy | the operator closes #409 |

## Blocking issues

None.

## Advisory notes

- **For the PR body** (from `handoff-F.md`, known issues): the wrong "Queued jobs" hint for a per-run job only a manual
  pool matches, the one plain runner a job cancelled before the next pass can leave until the idle timeout, and that
  prioritised repositories have no effect on the order of runs.
- A rise of a pool's plain share in the same pass in which a per-run runner leaves can keep the whole count unchanged,
  and is then not recorded as an autoscale (F's stated assumption; no test).
- `plain_share` can drop warm plain runners above those in service early, never below the minimum (read from the
  code, no test).
- Not covered by a test: a fleet pool of repositories; token registration on a machine; two fleet machines (the
  cross-host test uses one machine and the built-in host).
