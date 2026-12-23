# Handoff-T-green: Phase 7 - Start the oldest waiting run first, with runners registered for one run

**Date:** 2026-12-23
**Branch:** issue-409-oldest-run-first
**Issue:** #409
**Handoff-F reviewed:** `docs/handoffs/0409-oldest-run-first/handoff-F.md` (round 4, after R's second REWORK)
**Handoff-T-red:** `docs/handoffs/0409-oldest-run-first/handoff-T-red.md`

**Verdict: BLOCK.** Fourth round. F's round-4 fix is right and has tests. But the brief gained requirements after F's
round 4 began (six faults, two named conditions, a warm-runner rule), and none of them is implemented. Their tests are
written and **20 fail**: 17 in the reconciler, 3 in the API. F must change production code. No production code changed
in this phase. No UI surface.

This stage is the repeat the brief's last note asks for. The tests were written by the previous run of this stage and
were not written again, and the prototype was not repeated. This run read the changes, compared the tests with the
design notes' required tests, ran the three crates once with format and lint, and settled the verdict.

## What F must address

Fix the six faults and the count change together (brief, "Designs and decisions"). Tests without a path are in
`crates/gridops-reconciler/src/per_run_runner_tests/blocked_starts.rs`.

| # | Required | Failing tests |
|---|---|---|
| 1 | The desired count means plain runners only: reconciler, webhook, API `reconcile` and `scale` | `a_failed_per_run_start_removes_no_warm_plain_runner`, `a_failed_machine_start_whose_retry_works_removes_no_plain_runner`; API: `a_pool_reconcile_starts_no_plain_runner_in_a_per_run_runners_place`, `plain_per_run_and_starting_runners_together_never_exceed_…` (in `crates/gridops-api/tests/fleet_http/per_run_runners.rs`), `a_queued_job_raises_a_pools_count_only_for_a_plain_label_it_serves` |
| 2 | A runner on a silent machine stops counting after ten minutes, everywhere | `a_silent_machine_holds_its_run_for_ten_minutes_only`, `a_silent_machines_job_goes_to_another_platform_of_its_pool`, `a_silent_machines_late_runner_keeps_its_place_and_is_removed_when_the_machine_returns_with_nothing_to_do`, `a_queued_request_that_cannot_be_placed_frees_its_run_at_once` |
| 3 | An open circuit is tried once when its wait is over | `an_open_circuit_is_tried_once_when_its_wait_is_over` |
| 4 | A refused, held-back or deferred start stops only its own platform | `a_refused_tart_start_…`, `a_held_back_tart_start_…`, `a_background_tart_start_that_ends_deferred_…` |
| 5 | A request no machine can take holds no place, delays no earlier run and evicts nothing | `a_merge_queue_run_gets_the_next_machine_start`, `jobs_no_mac_can_take_hold_no_place_against_linux_jobs`, `a_job_no_mac_can_take_evicts_no_warm_linux_runner` |
| 6 | A quiet pool writes nothing again | `twenty_passes_with_every_second_start_deferred_write_nothing_new` |
| Condition | A pool never exceeds its maximum, **with two passes at once** | `plain_per_run_and_starting_runners_together_never_exceed_…` (reconciler): 8 runners in a pool of 4 |
| Warm runner | A request with no waiting job behind it evicts no idle runner | `a_queued_replacement_with_no_waiting_job_removes_no_idle_runner`, `a_replacement_waiting_only_for_the_machines_prepare_limit_removes_no_idle_runner` |

Also F's: `docs/per-run-runners.md` (the paragraph saying the count covers all runners), the OpenAPI description and
`CHANGELOG.md`, for decision 1 and for the warm-runner rule.

**Where to take care**

- **The design's rule for fault 4 is not enough.** It says a refusal with no `full_provider` blocks the built-in host.
  `full_provider` is set only for `host_capacity_exhausted` (see `evidence.md`), so a `vm_slot_busy` refusal of Tart
  has none, and Docker would still be blocked. `a_refused_tart_start_…` catches this.
- **Record the deferral once per pass**, not once per refused provider.
  `a_pool_with_everything_refused_says_once_that_it_waits` passes today and fails on that shortcut.
- **The maximum with two passes:** the runner inserts check a run's count but not the pool's maximum. From reading the
  code, plain runners are unguarded the same way without this change. A guard in the insert statements changes nothing
  for one process.
- **Fault 2:** job ownership already passes a silent machine's job on after 45 seconds. What holds the run is the count
  of runners on the way. Placements join runners on `workload_id`.

## The warm-runner item: one thing to report

`an_idle_runner_on_a_full_machine_still_leaves_when_another_pool_there_waits_with_a_job` holds only that the runner
leaves, which it does today. **The freed place does not reach the other pool:** admission gives it to the first pool's
own earlier queued request, and the other pool's request stays queued (seen by the previous run of this stage). The
brief says not to invent a mechanism for this, so the test asserts no more. The way out in the brief (take the item
out of #409 whole) still applies to F's part.

## Tests added or changed (uncommitted in the working tree)

| File | What |
|---|---|
| `per_run_runner_tests/blocked_starts.rs` (new) | 25 tests: 17 red, 4 for F's round-4 probes, 4 that hold today |
| `per_run_autoscale_tests.rs`, `per_run_hosts_tests.rs`, `gridops-core/tests/per_run_settled_plan.rs` (new) | Taken from `issue-409-prep`. One lint allow added in the hosts test, so a later merge of that branch conflicts there: keep this side |
| `per_run_runner_tests.rs` | Two tests leave their request queued on a **full** machine instead of a draining one (the question F left to T): under fault 5 a draining machine gets no request |
| `fleet_http/per_run_runners.rs` | The `reconcile` test now states the new count meaning, with a third case; new `reconcile`/`scale` maximum test; stub ids made unique |
| `webhooks/per_run_tests.rs` | A per-run job raises no count; renamed to say so |
| `start_tests.rs`, `main.rs` | A Docker-refusal switch in the stand-in manager; test `mod` lines |

Tests that **passed without a change** (beyond the probes): `a_finished_per_run_machine_runner_is_not_replaced_by_a_plain_one`,
`a_pool_with_everything_refused_says_once_that_it_waits`, `the_idle_timeout_still_lowers_a_pool_to_its_minimum`, and the
full-machine test above. Both named conditions of decisions 1 and 2 fail today.

In the maximum condition, a start request that only waits for a machine is not counted as a runner: it holds no
machine, and admission refuses it beyond the maximum. The test's comment says so.

**Satisfiability** (previous run of this stage). A rough prototype of the six fixes, in a scratch copy since removed,
passed the new and changed tests of the six faults and the two conditions, except the once-per-pass test, which its
shortcut failed as intended. The warm-runner tests were written afterwards and were not prototyped.

## GREEN confirmation

Not green. One run of the three crates in this stage: **1342 passed, 20 failed, 8 ignored.** The 20 are the tests in
the table above and no others, each on the assertion of its own behaviour.

F's round 4, checked by the previous run of this stage and not repeated: its four probe tests pass, and all four fail
with the five production files set back to `3738f51`; the prepared plan test fails on the old macro (`SCAN taken`).

## Tier 1 results

Run in this stage:

| Check | Command | Result |
|---|---|---|
| Tests | `cargo test -p gridops-core -p gridops-reconciler -p gridops-api --locked --no-fail-fast` | **FAIL**: 1342 passed, 20 failed (all intended), 8 ignored |
| Format | `cargo fmt --all -- --check` | PASS |
| Lint | `cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` | PASS |
| OpenAPI file parses | `jq -e . docs/openapi/gridops-v1.json` | PASS |

From the previous run of this stage, on the same production code:

| Check | Result |
|---|---|
| Workspace suite under `scripts/check-temp-leaks.sh` (before the warm-runner tests) | 1792 passed, 18 failed (all intended), 11 ignored; no temporary entries left |
| Server starts, real run: `local-run.py`, scenarios `order cancelled restart missed off` | PASS: 22 runners, 0 problems |

Cross-check of F's results: format and lint agree. No test that existed before this round fails, except the two API
tests rewritten for decision 1.

**Not run:** the `lost` scenario of the local run (about 12 minutes; round 4 does not touch lost starts), the web job
and `redocly lint` (no `node_modules`).

## Tier 2 results

| Check | Result |
|---|---|
| Each test the design notes require exists | PASS |
| Each test fails on the assertion of its own behaviour, not on setup | PASS (failure locations and messages read) |
| Migration `0068` and the host agent untouched by this phase | PASS |
| Each pool keeps its maximum | **FAIL** with two passes at once |
| No runner or job harmed by a start that can't be made | **FAIL** (faults 1 to 6) |

## Acceptance criteria status

| Criterion | Status |
|---|---|
| Oldest run first; merge queue and window; label contract; count per run; #402's guard | PASS (their tests pass) |
| Without per-run labels, behaviour as before | PASS today; the warm-runner rule is the one intended change |
| Starts that cannot be made (six) | **FAIL** |
| Pool maximum and machine budget | **FAIL** (two passes) |
| Silent machine's late runner | **FAIL** (no other pool serves the job) |
| Warm runner | **FAIL** |
| Measurement on real runs | Not testable before a deploy |

## Blocking issues

The table under "What F must address".

## Advisory notes

- No test for the "only if cheap" item (an idle plain runner counts as room for a per-run job).
- For the PR body, from the brief: a section "Changes for every pool, also without per-run labels" (warm-runner rule,
  the count's new meaning), the follow-up gridops#420, and the refusal of the setting on a non-ephemeral pool as a
  follow-up.
