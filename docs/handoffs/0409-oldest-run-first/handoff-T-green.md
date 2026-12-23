# Handoff-T-green: Phase 7 - Start the oldest waiting run first, with runners registered for one run

**Date:** 2026-12-23
**Branch:** issue-409-oldest-run-first
**Issue:** #409
**Handoff-F reviewed:** `docs/handoffs/0409-oldest-run-first/handoff-F.md` (round 5)
**Handoff-T-red:** `docs/handoffs/0409-oldest-run-first/handoff-T-red.md`

**Verdict: BLOCK.** F's round 5 is what F says it is: every test that existed before this stage passes, and format and
lint are clean. It does not contain what the brief's "Read this before you finish" asks for (added while round 5 ran):
the silent-machine rule, B2 and B3. As that section orders, this stage wrote their tests before any more production
code, removed the warm-runner tests, and blocks. **13 tests fail.** No production code changed. No UI surface.

## What F must address

Build section 6 of `silent-rule.md` in one go, with B2 and B3. Read `fix-traps.md` with it. Unless a path is given,
the tests are in `crates/gridops-reconciler/src/per_run_runner_tests/silent_machines.rs`.

| Required | Failing test | What it shows today |
|---|---|---|
| Rule 1: room given up after ten minutes, plain runners too | `an_idle_or_connecting_runner_on_a_silent_machine_gives_its_run_to_another_pool_after_ten_minutes` | A plain `preparing` runner keeps the job past the limit (the per-run cases pass) |
| Rule 2: no eviction on a machine unheard for 45 s | `an_idle_plain_runner_is_not_given_up_for_a_run_while_its_machine_is_out_of_reach` | The warm runner is removed at 2 minutes |
| Rule 3: a removed runner keeps its place | `a_runner_removed_just_before_or_during_the_silence_keeps_its_place` | A request waits in the pool; the other pool gets nothing |
| Rule 4: an unconfirmed start keeps its place and blocks no run | `an_unconfirmed_start_keeps_its_place_and_blocks_no_run` | The same |
| Rule 5: the built-in host takes no unproven place | `the_built_in_host_never_takes_the_place_of_a_runner_not_proven_gone` | It starts one, for runs and for plain jobs (the controls pass) |
| Rule 6: one place costs one warm runner | `one_place_costs_one_warm_runner` | Two are removed in the first pass |
| Rule 7: withdraw when the pool has no room | `a_waiting_request_is_withdrawn_when_its_pool_has_no_room_left` | The request stays and covers the run |
| Rule 8: a returned machine | `a_returned_machine_leaves_one_runner_per_job_and_every_place_is_accounted_for` | Late-success case: a start is recorded that admission refuses |
| Rule 9: an earlier epoch covers nothing | `a_runner_of_an_earlier_epoch_never_covers_its_run` | The job waits for it |
| Rule 12: the place count agrees with admission | `the_place_count_agrees_with_admission` | `uncertain`, row failed, row removed: recorded and refused |
| Plan test, long history | `a_pools_free_places_are_counted_from_the_live_placement_indexes` (`crates/gridops-core/tests/per_run_places_plan.rs`) | No step reads the 0059 partial indexes |
| B2 | `an_open_circuit_without_a_retry_time_is_tried_for_a_per_run_job` (`blocked_starts.rs`) | `blocked`, `scaling`, `active`: nothing started |
| B3 | `without_per_run_labels_a_queued_replacement_costs_an_idle_runner_as_before` (`blocked_starts.rs`) | The warm-runner rule still keeps the runner |

Also F's, without a test:

- B3 takes the warm-runner docs and CHANGELOG lines out too (and "Two things change"). Trap 11: keep
  `target_run_id IS NULL`, the exclusion of jobs that ask for their own run's label, and finding 5(c).
  `a_job_no_mac_can_take_evicts_no_warm_linux_runner` guards 5(c).
- Sections 1 to 5 of the rule go into `docs/per-run-runners.md`, with the table and the two accepted cases.
- S1 and S5 ("if small"): no test written.

**Where to take care**

- **Rule 6.** The second warm runner goes at the end of the pass: `evict_idle_fleet_runner` sees the request the
  pass has just recorded for the run. It happens with one waiting run too. No request may be recorded, and nothing
  evicted, while a place is coming back.
- The pool in that test still wants three plain runners. The rule's plain count may let a replacement be recorded
  while the place comes back; it must not take the freed place from the run with the first turn.

## Against the expected results in `fix-traps.md`

As expected: 2, 3, 4, 7, 9, 12 fail; 1 is mixed (per-run passes, plain fails); 5 fails where the row is failed or
deleted; 11 (`plain_jobs_and_pools_without_run_labels_ignore_silence`) passes.

| Differs | Why |
|---|---|
| 6 is red, expected green | See "Rule 6" above. Seen in a dump of the rows after pass 1: two plain runners deleted, one request queued with `pool_capacity_exhausted`. Still red with the second run taken out |
| 8: the late success is red, expected to pass | The test's pool has a second, healthy machine, so it can still be asked: once the unconfirmed row has failed, it records a start that admission refuses. The other three cases (preparation fails, start never delivered, still connecting) pass. The earlier epoch is test 9 |
| B2 is red only when the open pool is not the job's first choice | As the first choice it owns the job even when passed over, and starts it. The test has both orders |

**What test 8 covers of section 5:** preparation fails, start never received, late success, still connecting. Idle
with its job served elsewhere, and took the job with its row in service, are
`a_silent_machines_late_runner_keeps_its_place_...` (passes). A new epoch is test 9. Cleanup answered is the control
of test 5 and `proven gone` in test 12. Not tested at this level: a new agent session (the server sees no difference)
and a cleanup the agent refuses. Row three of the table and test 10 are out (#421).

**What the tests stand in for:** the five-minute start limit by the placement state the pass would set; a recovered
machine by its new epoch alone; silence by `last_heartbeat_at`. Test 12 lets a per-run runner hold the place, so
that no scale-down of plain runners moves the row.

## Tests added, changed and removed (uncommitted in the working tree)

| File | What |
|---|---|
| `per_run_runner_tests/silent_machines.rs` (new) | 11 tests: rules 1 to 9, 11, 12 |
| `gridops-core/tests/per_run_places_plan.rs` (new) | The plan test |
| `per_run_runner_tests/blocked_starts.rs` | Added: B2, B3, and `two_passes_at_once_never_exceed_a_plain_pools_maximum`. Maximum of the mixed condition now 3. Helpers shared with the new module |
| `per_run_runner_tests.rs` | The `mod` line |

Removed (B3): `a_queued_replacement_with_no_waiting_job_removes_no_idle_runner`,
`a_replacement_waiting_only_for_the_machines_prepare_limit_removes_no_idle_runner`,
`an_idle_runner_on_a_full_machine_still_leaves_when_another_pool_there_waits_with_a_job` (today's behaviour).
Kept: `the_idle_timeout_still_lowers_a_pool_to_its_minimum`.

**Two passes at once, plain runners only.** It passes on F's code. With the insert guard taken out it fails (4 runners
at a maximum of 3), and so does the mixed condition with its odd maximum. The mutation was undone and the file's hash
checked. F's two notes under "Tests that look wrong" are closed by this.

## GREEN confirmation

Not green. `cargo test -p gridops-core -p gridops-reconciler -p gridops-api --locked --no-fail-fast`, once:
**1361 passed, 13 failed, 8 ignored.** The 13 are the tests in the table, each on the assertion of its own behaviour.

F reported 1362 passed. With 3 tests removed and 15 added here, 1361 + 13 agrees: nothing that existed before fails.

## Tier 1 results

| Check | Command | Result |
|---|---|---|
| Tests | the command above | **FAIL**: 13 intended failures |
| Format | `cargo fmt --all -- --check` | PASS |
| Lint | `cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` | PASS |
| OpenAPI file parses | `jq -e . docs/openapi/gridops-v1.json` | PASS |
| Server starts, real run (`local-run.py`) | | **Not run** in this stage: the machine sentinel was YELLOW when the tests ended. F reports 22 runners, 0 problems. The production code must change anyway |

**Also not run:** the `lost` scenario, the other crates' tests, the web job and `redocly lint`.

## Tier 2 results

| Check | Result |
|---|---|
| Each test the rule requires exists (1 to 9, 11, 12, plan) | PASS |
| Each new failing test fails on behaviour, not on setup | PASS (messages read) |
| Plain pool keeps its maximum with two passes at once | PASS |
| Migration `0068` and the host agent untouched by this phase | PASS |
| Silent, unproven and earlier-epoch runners are counted by one rule | **FAIL** |
| Open circuit without a retry time | **FAIL** |

## Acceptance criteria status

| Criterion | Status |
|---|---|
| Oldest run first; merge queue and window; label contract; count per run; #402's guard | PASS |
| Pool maximum, also with two passes at once | PASS |
| Starts that cannot be made (the six of round 4) | PASS |
| Runners on silent machines (the one rule) | **FAIL** |
| Open circuit is tried again (B2) | **FAIL** |
| Pools without per-run labels keep their eviction rule (B3) | **FAIL** |
| Measurement on real runs | Not testable before a deploy |

## Blocking issues

The table under "What F must address".

## Advisory notes

- For the PR body: the warm-runner item went to #405; S2 and S3 as existing behaviour; #420, #421 and #422; one
  sentence that the freed place goes to its own pool's earlier request.
- `evidence.md`: four entries added for the facts the new tests rely on. B3 will move lines F's entries cite.
