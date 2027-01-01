# Handoff-T-green: Phase 7 - a job that needs the room of several runners is placed within a bound (#477)

**Date:** 2027-01-01
**Branch:** issue-0477-large-request-bound
**Issue:** #477
**Handoff-F reviewed:** `docs/handoffs/0477-large-request-bound/handoff-F.md` (with its fix round for change #510)
**Handoff-T-red:** `docs/handoffs/0477-large-request-bound/handoff-T-red.md`

## This round: the fix round for change #510 (1:11 PM MST)

**Verdict: PASS.** No production code has to change.

**One test repaired**, the one F handed over: `fresh_database_applies_every_migration` in `crates/gridops-core/src/db.rs` (test module
only) still counted the tables from before migration `0071`. The count is now 84, and the test names `fleet_room_waits` beside the
other tables. This was the failing test in CI. It ran and passes.

**The merged tree** (with master at `8b090b31`) was run again:

| Check | Command | Result |
|---|---|---|
| Fleet and database unit tests | `cargo test -p gridops-core --lib -- fleet:: db::tests` | 286 passed, 0 failed, 2 ignored - PASS |
| Integration, core | `cargo test -p gridops-core --test fleet_schema --test pool_delete --test api_tokens --test fleet_contracts` | 18, 10, 11 and 4 passed - PASS |
| Reconciler | `cargo test -p gridops-reconciler -- given_up per_run tart_outage start_tests` | 332 passed, 2 ignored - PASS |
| API | `cargo test -p gridops-api -- job_timing token_access api_tokens health` | 107 passed, 4 ignored - PASS |
| Web | `npx vitest run fleet-waiting-reason fleet-api-tokens api-tokens-section --maxWorkers=2` | 27 passed - PASS |
| Format | `cargo fmt --all -- --check` | clean - PASS |
| Lints | `cargo clippy` for core, reconciler and API, all targets, `-D warnings -A clippy::unused_async_trait_impl` | clean - PASS |
| Web lint | `npx eslint` on the two web files of #477 | clean - PASS |

My results agree with F's; the one failure F reported is the test repaired here.

**The merge, checked:** against master, `CHANGELOG.md` only adds the two #477 entries; master adds no migration, so `0071` keeps its
number; no conflict marker is left. A search of the added lines against master and of the branch's commit messages for machine,
account and place names and home-directory paths finds none.

The wording note about `brief.md` from the earlier round is resolved: the lines were reworded and the unpushed history rewritten, and
the second spec audit confirmed it.

## GREEN confirmation (first round, still true)

The 25 tests of Phase 4 pass, and one test added in the first round of this phase. Nothing is skipped or weakened.

**Added then:** `a_platform_placed_by_the_scan_hands_the_hold_on_in_the_same_slice` (`admission_room_tests.rs`, integration). F named
this path as untested: the platform a machine is held for is placed by the scan itself, and the hold is decided again before the scan
goes on (rule 6). A trigger gives room back when the first small request's reason is written, so the path is reached without timing.
That it would fail without the second decision is read from the code, not run.

**The tests pin the behavior.** The spot check is the Phase 4 run: the 25 tests failed on their assertions on the code without the
rule. The repaired database test failed in CI with the old count (84 tables found, 83 expected).

**F's "Tests that look wrong":** none is wrong. `admission_shared_tests.rs` still calls `serve_ahead` with four arguments, through F's
`#[cfg(test)]` function. I left the call: changing it would leave that function unused, and removing it is a production edit.

## Tier 1 results not repeated in this round

| Check | Result |
|---|---|
| Type check, `npx tsc --noEmit -p .` | first round: 81 errors, as in Phase 4, none in a changed file; not run again |
| Server start and API smoke | not run: #477 changes no endpoint; the migration is applied by every database test |
| Playwright and the full suites | not run: the brief allows module runs only; CI runs them |

## Tier 2 results

The production code of #477 is the same as in the first round, so the checks made by reading stand.

| Check | Method | Result |
|---|---|---|
| Coverage | the 16 cases of the brief against the test list of `handoff-T-red.md` | each has a test - PASS |
| Refresh at most once a minute (no test) | read `write_down`: `seen_at` changes only when it is `SEEN_EVERY_MILLIS` old, and nothing is written when nothing changed | PASS |
| Query plan (no test) | migrations applied in memory, `EXPLAIN QUERY PLAN`: the read of the waits finds requests through `workload_intents_queue_idx`; the persistent allocations go through `capacity_allocations_domain_idx` | PASS |
| Docs (W-18, W-19, rules 8, 10b, 10c) | read the diff: reason in the three places, both older #477 notes point to the rule, the two limits and the busy-prepare exception are there | PASS |
| Test quality and proportion | one behaviour per test, integration tier as the neighbours | PASS |
| Type safety | no `any`, no new suppression | PASS |
| Error handling | a busy database skips the upkeep, other errors go up (lock test) | PASS |
| Data integrity | one row per platform, cascade with the platform, the update is keyed on `waiting_since` | PASS |
| Security | no new endpoint or input; every SQL value is bound | PASS |
| Migration safety | one new empty table; the CHANGELOG gives the rollback steps | PASS |

## Acceptance criteria status

The issue's two boxes, as the brief puts them.

| Criterion | Status | Backing tests |
|---|---|---|
| A job that needs the room of several runners is placed within a bound on full machines | PASS | `a_large_request_is_placed_an_hour_and_four_ended_runners_later`, `a_hold_outlives_the_time_until_the_pool_asks_again`, `a_machine_with_room_that_is_still_preparing_is_held`, `a_request_outside_the_slice_has_its_hold_and_its_turn` |
| Small jobs are not starved and room is not left empty for long: one machine at most, only after an hour, and it ends | PASS | `one_machine_is_held_the_one_closest_to_fitting`, `of_two_waiting_platforms_the_older_holds_and_the_other_after_it`, `a_platform_no_machine_can_be_held_for_is_passed_over`, `nothing_is_held_when_the_large_request_fits_another_machine`, `room_of_persistent_runners_is_not_waited_for`, `a_hold_ends_when_nobody_asks_again` |

## Blocking issues

None.

## Advisory notes

- `admit_operation` and `serve_ahead` are functions for tests only, kept so that older tests compile unchanged.
- `HOLD_AFTER_MILLIS` is a plain constant, not the macro pair the brief describes (F's deviation, with its reason). The behaviour is
  the same.
- The pool page's new text was rendered by the spec audit at three widths; it is long on a phone.
