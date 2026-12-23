# Handoff-T-green: Phase 7 - Start the oldest waiting run first, with runners registered for one run

**Date:** 2026-12-23
**Branch:** issue-409-oldest-run-first
**Issue:** #409
**Handoff-F reviewed:** `docs/handoffs/0409-oldest-run-first/handoff-F.md`
**Handoff-T-red:** `docs/handoffs/0409-oldest-run-first/handoff-T-red.md`

**Verdict: BLOCK.** F's own results reproduce, but a test added in this phase shows that a new removal path
(`make_room`) removes a runner a job was given to. The setup documentation also misses one way a job waits for ever.

## GREEN confirmation

On F's commit, before any change of mine: `cargo test -p gridops-core -p gridops-reconciler -p gridops-api --locked
--no-fail-fast` exits 0. All 34 Phase-5 RED tests pass (reconciler 219 passed, API 211 + 42 + 196, core 455 unit tests).

With the tests added now: `sh scripts/check-temp-leaks.sh cargo test --workspace --locked --no-fail-fast` gives 1777
passed, **1 failed**, 11 ignored, and no temporary entries left behind. The failure:

```
per_run_runner_tests::an_idle_plain_runner_makes_room_for_a_run_unless_a_job_names_it
  panicked at crates/gridops-reconciler/src/per_run_runner_tests.rs:953:13:
  a runner a job was given to was removed
```

**The tests still fail when the behaviour is removed** (each fault was put in alone, then the file restored):

| Fault | Test that failed |
|---|---|
| A per-run job is offered to a pool whose circuit is open | `a_per_run_job_passes_over_a_pool_whose_circuit_is_open` |
| The fleet insert skips the run's count | `the_fleet_insert_records_no_runner_its_run_or_pool_cannot_have` |
| The API's scale-down takes per-run runners | `a_pool_action_leaves_per_run_runners_to_the_reconciler` |

T-red's 11 faults were run against a prototype, not against F's code, and were not repeated.

## Tests changed in this phase

F flagged no test as wrong. I did what T-red left for this phase and covered part of F's "behaviour without a test".

| Test | Pins | Where |
|---|---|---|
| `an_idle_plain_runner_makes_room_for_a_run_unless_a_job_names_it` (**fails**) | A full pool gives an idle plain runner's place to a run and gets its minimum back; a runner a job names stays | `per_run_runner_tests.rs` |
| `the_sql_and_the_rust_parser_name_the_same_labels_as_a_runs_own` | SQL and Rust agree over the label table and a job's other labels | core `tests/per_run_runners.rs` |
| `a_per_run_job_passes_over_a_pool_whose_circuit_is_open` | No per-run job waits on an open circuit while another pool has room | same |
| `the_count_and_the_clean_up_scan_neither_runners_nor_workflow_jobs` | Query plans of the five public statements | same |
| `the_idle_plain_runners_are_searched_not_scanned` | Query plan | core `autoscaling.rs` test module |
| `the_replacement_insert_scans_neither_runners_nor_workflow_jobs` | Query plan | core `fleet/registry/query_plan_tests.rs` |
| `the_fleet_insert_records_no_runner_its_run_or_pool_cannot_have` | The fleet statement's own guard (count, #402) and plan | new `per_run_fleet_tests.rs` |
| `the_host_insert_and_the_eviction_scan_neither_runners_nor_workflow_jobs` | Query plans | `per_run_runner_tests.rs` |
| `a_pool_action_leaves_per_run_runners_to_the_reconciler` | The API's rotate, scale-down and pause leave per-run runners | API `fleet_http/per_run_runners.rs` |

The test helper `switch()` now requires the setting to exist. `fleet.rs` gained only a `#[cfg(test)]` mount line for
the new test file. No production code changed.

## Tier 1 results

| Check | Command | Result |
|---|---|---|
| Format | `cargo fmt --all -- --check` | PASS |
| Lint | `cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` | PASS |
| Tests | the workspace command above | **FAIL** (the one new test) |
| Server starts, real run | `python3 -I docs/handoffs/0409-oldest-run-first/local-run.py <gridops-api> <gridops-reconciler>`, all six scenarios | PASS: 23 runners, 0 problems |

The real run matches F's table: the order, 124 s to remove a cancelled run's runner, the lost start given up after
606 s. It reported one "one too many" note in the scenario without webhooks, as F describes.

**Not run:** the web job (`npm` build, lint, test, a11y) and `redocly lint`. There is no `node_modules` here, and
#409 changes no web source; its only OpenAPI change is to descriptions. CI runs them.

## Tier 2 results

| Check | Method | Result |
|---|---|---|
| Coverage of the brief's test list | Read against the tests | PASS, with the gaps under Advisory |
| Test quality and proportion | Each new test names one behaviour; plan tests are grouped by crate and visibility | PASS |
| Every runner insert | F's table of four; the API one unchanged but for a comment, with its plain-label and 409 test | PASS |
| Data integrity: count under concurrency | Two-pass test (host), statement test (fleet), retry test | PASS |
| Removal safety | Read of every new removal path | **FAIL** (blocking 1) |
| No job waits for ever | `docs/per-run-runners.md` against the pool states | **FAIL** (blocking 2) |
| Migration | Columns and a partial index; root pages unchanged | PASS |
| API contract and security | Field on the four operations, audited; no new route or auth path | PASS |
| Query plans | New plan tests | PASS |

## Acceptance criteria status

| Criterion | Status | Backed by |
|---|---|---|
| No job starts while an older run has one waiting without a runner | PASS | `the_run_that_has_waited_longest_gets_all_its_runners_first`, local run `order` |
| Cancelling a run frees its idle runners' slots | PASS | `a_cancelled_runs_idle_runner_makes_room_for_the_next_run` |
| A runner that has accepted a job is never removed | **FAIL** | the clean-up passes; `make_room` fails the new test |
| Without per-run labels, behaviour is as before | PASS | `a_queue_without_per_run_labels_is_served_as_before_whatever_the_setting` |
| Label contract: only the run's label, own run id only | PASS | registration tests, label table through both matchers |
| Merge queue and priority window; faked branch gains nothing | PASS | `merge_queue_runs_and_long_waits_go_before_other_runs` |
| Count per run across pools and passes | PASS | the mixed-pools, two-pass and retry tests |
| #402's guard holds | PASS | the pool-being-deleted tests and the fleet statement test |
| Measurement repeated on real runs | Not testable before a deploy | the operator closes #409 |

## Blocking issues

**1. `make_room` removes a plain runner a job names** (`crates/gridops-core/src/per_run.rs`,
`runner_is_settled_idle!`). The "no open job names it" check matches `taken.run_id=<runner>.target_run_id`. For a
plain runner that is NULL, so `NOT EXISTS` is always true and the name, GitHub id and `current_job_id` checks never
apply. `make_room` uses this predicate on plain runners only. A plain runner that GitHub gave a job and that is not
yet marked busy (the #405 fault) is deregistered and its container removed; only GitHub's refusal to delete a busy
runner stands in the way. The brief forbids this, and both the macro's comment and `docs/per-run-runners.md` promise
otherwise. F must apply the check to plain runners too, over the open jobs (`status<>'completed'`) and without a scan
of finished ones. One form that passes all the per-run tests here (tried, then removed):
`(<runner>.target_run_id IS NULL OR taken.run_id=<runner>.target_run_id) AND taken.status<>'completed' AND (...)`.

**2. A manual-mode pool is missing from "When a job waits"** (`docs/per-run-runners.md`). With autoscaling off, a
pool owns no queued job (`PoolStanding::scaler_counts`, and the webhook filters `autoscaling_enabled=1`), and its
standing runners carry no run label. A per-run job whose label only such pools carry is never served, whatever
`perRunRunners` says, while its plain form is served today. Queued jobs shows `manual_pool` and says it waits for one
of the pool's own runners to be free, which is not true for this job. The brief requires every such case in the
table and the PR body. F must add the row, and add to the switch-on steps that every pool with the label must
autoscale (the listing command does not show that today). Correcting the Queued jobs text for a per-run job is F's
call; say in the handoff which it is.

## Advisory notes

- **Desired count (from reading the code, no test):** `plain_share` takes the per-run jobs that want a runner off the
  desired count in every pass, whether or not a job event had raised it. In an autoscaling pool, warm plain runners
  above those in service can be dropped early. Never below the minimum; manual pools are unaffected.
- F's known issue (a job cancelled before the next pass leaves one plain runner until the idle timeout) is real and
  belongs in the PR body.
- Not covered by a test: a fleet pool of repositories; token registration on a machine (it takes the same `labels`
  and `exclusive` values as the tested just-in-time path); several fleet machines (the count is database-wide);
  a paused pool and a switched-off built-in host draining per-run runners.
