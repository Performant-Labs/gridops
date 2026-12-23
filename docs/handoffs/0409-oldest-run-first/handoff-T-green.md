# Handoff-T-green: Phase 7 - Start the oldest waiting run first, with runners registered for one run

**Date:** 2026-12-23
**Branch:** issue-409-oldest-run-first
**Issue:** #409
**Handoff-F reviewed:** `docs/handoffs/0409-oldest-run-first/handoff-F.md` (round 6)
**Handoff-T-red:** `docs/handoffs/0409-oldest-run-first/handoff-T-red.md`

**Verdict: BLOCK.** F's round 6 holds: the silent-machine rule, B2 and B3 pass their tests once three wrong tests of
mine are repaired. The separate review of round 6 (`round6.md`) has two blockers and some small items. As the brief
orders, this stage wrote their tests first. I checked each case against the code and all of them hold. **8 tests
fail**, each on its own assertion. No production behaviour changed. No UI surface.

## What F must address

Unless a path is given, the tests are in `crates/gridops-reconciler/src/per_run_runner_tests/place_kept.rs`.

| Item | Failing test | What it shows today |
|---|---|---|
| R1, minimum 1, maximum 2 | `a_run_gets_the_place_of_the_warm_runner_though_the_minimum_is_then_short` | The place the warm runner leaves goes to a plain runner; the run has none |
| R1, minimum 2, maximum 2 | `a_plain_request_queued_before_the_run_does_not_take_the_place_kept_for_it` | The same, for a request queued before the run |
| R1, no spare runner | `younger_plain_jobs_do_not_take_the_place_an_older_run_waits_for` | A younger plain job is asked for ahead of the run |
| R1, plain holder | `the_place_count_agrees_with_admission` (`silent_machines.rs`) | Holder's row gone 11 minutes: a plain start is recorded that admission refuses |
| R2 | `a_pool_below_zero_still_gives_up_warm_runners_for_a_run_one_at_a_time` | Both warm runners stay; no place is made |
| Paused machine | `a_warm_runner_on_a_paused_machine_is_not_given_up_for_a_run` | Its warm runner is removed (the control, not paused, passes) |
| S1 | `while_runs_wait_a_pool_asks_a_platform_for_one_plain_runner_at_a_time` | 3 plain requests wait |
| S5 | `a_later_start_that_fails_does_not_lose_the_deferral_of_the_same_pass` | No "Runner provisioning waiting" event |

Also F's, without a test: `docs/per-run-runners.md` must be true for R1 and R2.

**Where to take care**

- **R1.** "While a run waits" includes a run whose request is already queued. S1 needs that reading: after the first
  pass the run has a request and is no longer in `demand.wanted`.
- **R1.** Once the run has its place, a plain request for a pool short of its minimum is fine. No test forbids it.
- **A plain request queued just before a run arrives** may still take the place that comes free when nothing is stuck
  (the review calls it bounded, not a blocker). The admission test avoids that case in "proven gone".

A rough throwaway version of the fixes passed all of R1, R2, the paused machine, S1 and S5, so the tests can be met.
It was not run against the rest of the suite and is not a design. It was removed with `git checkout`, and the four
production files' hashes match the ones taken before it.

## F's three "Tests that look wrong": all three were wrong, and are repaired

| Test | What was wrong | Now |
|---|---|---|
| `a_pools_free_places_are_counted_from_the_live_placement_indexes` | Its setup named a table that does not exist. My round 5 handoff said it failed on the plan; it never reached it | Passes |
| `a_per_run_job_passes_over_a_pool_whose_circuit_is_open` | No retry time, which B2 makes due | Retry time ahead; passes |
| `a_runner_of_an_earlier_epoch_never_covers_its_run` | Gave work authority without an inventory, which the server never does | Both real states (no authority yet; inventory delivered) at maximum 5 and 1; passes, with F's table of results |

## Other test changes the review asked for

| Test | Change | Result |
|---|---|---|
| `one_place_costs_one_warm_runner` | The minimum stays 3 | Passes; fails with `kept` taken out of the plain check |
| `the_place_count_agrees_with_admission` | Adds a plain holder, maximum 2, a warm runner beside it | Red (R1) |
| `a_pools_room_is_counted_without_walking_its_history` (new, `gridops-core/src/autoscaling_per_run_plan_tests.rs`) | Plan of `pool_room!`, both forms | Passes already |
| `the_eviction_reads_live_placements_and_walks_no_pools_history` (new) | Plan of the eviction query | Passes already |
| The place-count plan test | Also refuses a walk of the pool's rows | Passes already |

All three plan tests fail when the status can no longer bound the pool's index (`+status`), which walks the pool's
history. `pool_room!` is private, so `autoscaling.rs` gained a three-line `#[cfg(test)]` module declaration, the only
edit in a production file. Its fixture needs several pools and statuses: with one of each, SQLite scans `runners`,
for master's query too under the system SQLite.

## GREEN confirmation

Not green. `cargo test -p gridops-core -p gridops-reconciler -p gridops-api --locked --no-fail-fast`, once, on the
final tests: **1375 passed, 8 failed, 8 ignored.** The 8 are the tests in the first table.

F reported 1371 passed, 3 failed. With the 3 repaired, 1 turned red and 2 new passing tests, 1375 agrees: nothing
else changed.

## Tier 1 results

| Check | Command | Result |
|---|---|---|
| Tests | the command above | **FAIL**: 8 intended failures |
| Format | `cargo fmt --all -- --check` | PASS |
| Lint | `cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` | PASS |
| OpenAPI file parses | `jq -e . docs/openapi/gridops-v1.json` | PASS |
| Server starts, real run | `local-run.py order cancelled restart missed off` | PASS: 22 runners, 0 problems |

**Not run:** the `lost` scenario, the other crates' tests, the web job and `redocly lint`. The machine was YELLOW for
most of the stage, with no memory pressure and about 36 GB available, so builds went ahead.

## Tier 2 results

| Check | Result |
|---|---|
| A test for each item of the review that code can show | PASS |
| Each new failing test fails on behaviour, not on setup | PASS (messages read) |
| Migration `0068` unchanged since first committed; host agent and web app as on the base | PASS |
| The place kept for a run; a pool below zero; a paused machine | **FAIL** (R1, R2, paused) |
| One plain request per platform; a deferral survives a later error | **FAIL** (S1, S5) |

## Acceptance criteria status

| Criterion | Status |
|---|---|
| Oldest run first; merge queue and window; label contract; count per run; #402's guard | PASS |
| Pool maximum, also with two passes at once | PASS |
| Runners on silent machines (the one rule), B2, B3 | PASS |
| No job waits for ever (a run whose place is kept, or in a pool below zero) | **FAIL** |
| Measurement on real runs | Not testable before a deploy |

## Blocking issues

R1 and R2 (a run waits without limit). The paused machine, S1 and S5 are the review's small items, red in the same
round.

## Advisory notes

- For the PR body: the warm-runner item went to #405; S2 and S3 as existing behaviour; #420, #421 and #422; one
  sentence that the freed place goes to its own pool's earlier request.
- `evidence.md`: one entry added (pausing clears work authority), two sentences brought up to date.
