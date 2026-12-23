# Handoff-T-green: Phase 7 - Never evict a runner that is still connecting or has accepted a job

**Date:** 2026-12-23
**Branch:** issue-405-idle-eviction
**Issue:** #405
**Handoff-F reviewed:** `docs/handoffs/0405-idle-eviction/handoff-F.md`
**Handoff-T-red:** `docs/handoffs/0405-idle-eviction/handoff-T-red.md`

**Verdict: PASS.** No production code has to change. No UI surface, so U is N/A; ready for S.

## Tests added or changed in this phase

F flagged no test as wrong. These close what F listed as untested, plus the plan tests the brief requires.

| Test | Pins |
|---|---|
| `a_job_that_arrives_while_github_is_asked_keeps_the_runner` | The claim asks the database again: a job stored while GitHub's answer is out keeps the runner, whether it only waits or names it |
| `two_passes_at_once_take_one_idle_runner_once` (extended) | Now also two processes, each with its own memory |
| `a_runner_that_lost_its_connection_is_taken_only_after_the_limit_offline` | F's offline rule: seen online then offline, taken only after the registration limit offline |
| `a_pass_asks_github_about_eight_runners_at_most_and_stops_at_an_idle_one` | The bound of 8, the order, and no lookup after the runner that is taken |
| `the_pick_and_the_claim_read_runners_and_jobs_through_indexes` | Plans of `IDLE_FLEET_RUNNERS` and `CLAIM_IDLE_FLEET_RUNNER`: named indexes, no full scan |
| `the_settled_idle_check_reads_runners_and_jobs_through_indexes` (core) | Plans of `SETTLED_RUNNERS`, `RUNNERS_WITH_AN_OPEN_JOB`, `SETTLED_RUN_RUNNERS`; a per-run runner's jobs are still read by run |

`evidence.md` has six new entries for unchanged source the tests rely on.

## GREEN confirmation

F's command first, on F's commit: `cargo test -p gridops-reconciler -p gridops-core --locked --no-fail-fast`, exit 0.
Reconciler 230 passed, `per_run_runners` 5 passed, core unit 457 passed. This matches F.

With the tests above, `sh scripts/check-temp-leaks.sh cargo test --workspace --locked --no-fail-fast` (CI's command plus
`--no-fail-fast`): reconciler 234 passed, `per_run_runners` 6 passed, no temporary entries left. Over the workspace 1798
passed, 12 ignored, 14 failed, all in `gridops-manager`, all `path must be shorter than SUN_LEN`: the run's temporary
directory is too long for the Unix sockets those tests make. That crate is not in the diff. Rerun with a short temporary
directory: `cargo test -p gridops-manager --locked`, 117 passed, 0 failed.

**Spot-checks.** Faults put into F's code one at a time, each file restored afterwards. Each failed the test meant for it:

| Fault | Failed |
|---|---|
| Claim checks only `updated_at` | the job-arrives test (and the plan test) |
| Offline counts from the start, though the runner was seen online | the lost-connection limit test |
| 9 lookups | the bound test |
| GitHub's `busy` read as listening | the accepted-a-job test (F) |
| No listening grace | 7 tests, A among them |
| Excess removal ignores open jobs | the smaller-pool test |
| Rebalancing not filtered | the rebalancing test |
| Open jobs read without the index | the plan test |

A, B and F failed on the old code for the issue's reasons (`handoff-T-red.md`).

## Tier 1 results

| Check | Command | Result |
|---|---|---|
| Format | `cargo fmt --all -- --check` | PASS |
| Lint | `cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` | PASS (first run flagged a large future in a test of mine; fixed) |
| Build and tests | above | PASS |
| Server start and smoke | not run | The reconciler drives this machine's containers, which the brief says not to touch, and has no HTTP surface. Whole passes run in its tests |
| Frontend build, Playwright | not run | No file under `src/` or `tests/` and no API response changed |

## Tier 2 results

| Check | Result |
|---|---|
| A test for each acceptance criterion | PASS |
| Test quality and proportion | PASS: each new test names one behavior and failed under its own fault; the two processes case extends an existing test |
| Types and errors | PASS: clippy clean; a failed lookup, a missing id and missing credentials keep the runner |
| Data integrity | PASS: conditional claim; one removal and one audit row with two passes or processes |
| API contract | PASS against the stand-in GitHub: organization and repository lookup paths. The real GitHub was not asked |
| Security | PASS: no new input or route |
| Migration safety | N/A: no migration |

## Acceptance criteria status

| Criterion | Status | Tests |
|---|---|---|
| 1. Connecting is not idle time (A) | PASS | `a_slow_connection_...`, `a_lost_connection_...`, `a_connecting_runner_does_not_hide_...` |
| 2. A runner with a job stays (B, F) | PASS | `a_runner_that_accepted_a_job_...`, `a_job_queued_anywhere_...`, `a_job_that_arrives_...`, `an_open_job_of_any_run_...` |
| 3. Never connects: removed past the limit | PASS | `a_runner_that_never_connects_...`, `a_runner_that_lost_its_connection_...` |
| 4. Organization runners look at every repository | PASS | `a_job_queued_anywhere_...` |
| 5. A really idle runner is released | PASS for GitHub runners; see note 2 | `a_slow_connection_...`, `a_runner_that_never_connects_...` |
| Errors or no id keep the runner | PASS | `a_runner_github_cannot_be_asked_about_is_kept` |
| Two passes at once | PASS | `two_passes_at_once_...` |
| Siblings | PASS | `rebalancing_takes_no_runner_...`, `a_smaller_pool_loses_...` |
| Per-run runners unchanged | PASS | #409's tests, unchanged but for helper visibility |
| Plan tests | PASS | the two plan tests |

## Blocking issues

None.

## Advisory notes

1. **Coming merge with #409.** Two later commits on `issue-409-oldest-run-first` (up to `a2d19b9`) are not in this branch.
   They widen the same macro in another form, `target_run_id IS NULL OR taken.run_id=...`, and add their own plan test.
   Expect conflicts in `per_run.rs` and `per_run_runners.rs`. F's two-case form keeps per-run runners on the run index; the
   core plan test here fails if that is lost. Keep one widening, not both.
2. **GitLab fleet runners are no longer evicted**, as they have no GitHub id. This follows the brief's rule 1 but narrows
   "released as today". They leave by their wait timeout (600 s unless the pool sets another). Name it on the PR.
3. **Rebalancing now takes only `online` or `idle` runners**, so it no longer moves a `paused` or `stopped` one. F's handoff
   does not say this. It follows from the shared check; name it on the PR.
4. More than 8 runners that stay kept (for example repeated "not found" answers) hide an idle one behind them.
5. The brief's item 4 expects `workflow_runs`' repository/status index. The query leads with the open jobs and reads runs by
   primary key, so no table is scanned in full.
6. The 10 second lookup limit has no test.
7. An idle runner is released about 2 minutes later than before, and the grace restarts with the reconciler.
8. `gridops-manager`'s socket tests fail under the run's long temporary directory. Not part of this change.
