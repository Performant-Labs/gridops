# Handoff-T-green: Phase 7 - a job that needs the room of several runners is placed within a bound (#477)

**Date:** 2027-01-01
**Branch:** issue-0477-large-request-bound
**Issue:** #477
**Handoff-F reviewed:** `docs/handoffs/0477-large-request-bound/handoff-F.md`
**Handoff-T-red:** `docs/handoffs/0477-large-request-bound/handoff-T-red.md`

## GREEN confirmation

All 25 tests of Phase 4 pass, and one test added in this phase. Nothing is skipped or weakened.

**Added:** `a_platform_placed_by_the_scan_hands_the_hold_on_in_the_same_slice` (`admission_room_tests.rs`, integration). F named this path as
untested: the platform a machine is held for is placed by the scan itself, and the hold is decided again before the scan goes on (rule 6).
A trigger gives room back when the first small request's reason is written, so the path is reached without timing. Without the second
decision no machine would be held after the slice and the later small request would take the free place on `B`; the test asserts both.
That is read from the code, not run: I changed no production file.

**The tests pin the behavior.** The spot check is the Phase 4 run: the 25 tests failed on their assertions on the code without the rule.

**F's "Tests that look wrong":** none is wrong. `admission_shared_tests.rs` still calls `serve_ahead` with four arguments, through F's
`#[cfg(test)]` function. I left the call: changing it would leave that function unused, and removing it is a production edit.

## Tier 1 results

Run under the run's build guard. All my results agree with F's (282 plus the added test is 283).

| Check | Command | Result |
|---|---|---|
| Fleet unit tests | `cargo test -p gridops-core --lib -- fleet::` | 283 passed, 0 failed, 2 ignored (measurements) - PASS |
| Schema and pool deletion | `cargo test -p gridops-core --test fleet_schema --test pool_delete` | 18 and 10 passed - PASS |
| Reconciler | `cargo test -p gridops-reconciler per_run`, `... given_up` | 267 passed, 1 ignored; 11 passed - PASS |
| Format | `cargo fmt --all -- --check` | clean - PASS |
| Lints | `cargo clippy -p gridops-core -p gridops-reconciler --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` | clean - PASS |
| Web | `npx vitest run` on the new file and five files that use the pool page or waiting reasons, 2 threads | 33 passed - PASS |
| Web lint | `npx eslint` on the two web files | clean - PASS |
| Type check | `npx tsc --noEmit -p .` | 81 errors, as in Phase 4, none in a changed file |
| Server start and API smoke | not run: no endpoint changes; the migration is applied by every database test | N/A |

The shared compile cache that failed for T and F in earlier phases worked in this phase.

## Tier 2 results

| Check | Method | Result |
|---|---|---|
| Coverage | the 16 cases of the brief against the test list of `handoff-T-red.md` | each has a test - PASS |
| Refresh at most once a minute (no test) | read `write_down`: `seen_at` changes only when it is `SEEN_EVERY_MILLIS` old, and nothing is written when nothing changed | PASS |
| Query plan (no test) | migrations applied in memory, `EXPLAIN QUERY PLAN`: `ROOM_WAITS` finds requests through `workload_intents_queue_idx (status, pool_id, profile_id)`; the persistent allocations go through `capacity_allocations_domain_idx` | PASS |
| Docs (W-18, W-19, rules 8, 10b, 10c) | read the diff: reason in the three places, both older #477 notes point to the rule, the two limits and the busy-prepare exception are there | PASS |
| Test quality and proportion | one behaviour per test, integration tier as the neighbours; the added test covers a path no other does | PASS |
| Type safety | no `any`, no new suppression | PASS |
| Error handling | a busy database skips the upkeep, other errors go up (lock test) | PASS |
| Data integrity | one row per platform, cascade with the platform, no machine deletion exists; the update is keyed on `waiting_since`, so a wait begun meanwhile is not overwritten | PASS |
| Security | no new endpoint or input; every SQL value is bound | PASS |
| Migration safety | one new empty table; the drop in the rollback steps of the CHANGELOG runs with foreign keys on and leaves no violation | PASS |
| Neutral words (public repository) | search of the diff, the handoffs and the commit messages | the code, docs and commit messages are clean; one line of `brief.md` is not, see below |
| Playwright | not run: the brief allows module runs only, and the change to the page is one line of text | not run, CI runs it |

## Acceptance criteria status

The issue's two boxes, as the brief puts them.

| Criterion | Status | Backing tests |
|---|---|---|
| A job that needs the room of several runners is placed within a bound on full machines | PASS | `a_large_request_is_placed_an_hour_and_four_ended_runners_later`, `a_hold_outlives_the_time_until_the_pool_asks_again`, `a_machine_with_room_that_is_still_preparing_is_held`, `a_request_outside_the_slice_has_its_hold_and_its_turn` |
| Small jobs are not starved and room is not left empty for long: one machine at most, only after an hour, and it ends | PASS | `one_machine_is_held_the_one_closest_to_fitting`, `of_two_waiting_platforms_the_older_holds_and_the_other_after_it`, `a_platform_no_machine_can_be_held_for_is_passed_over`, `nothing_is_held_when_the_large_request_fits_another_machine`, `room_of_persistent_runners_is_not_waited_for`, `a_hold_ends_when_nobody_asks_again` |

## Blocking issues

None for F: no production code has to change.

**For the orchestrator, before the first push:** the first bullet of "Limits" in `docs/handoffs/0477-large-request-bound/brief.md` names a
build machine (in the file name of a build settings script) and names paths under a home directory. The repository is public and the brief
itself asks for neutral words. That name is nowhere on the base commit, and the branch is not on the remote yet. Rewording the line does
not take it out of the earlier commits of this branch, so the branch history has to be dealt with too before it is pushed. I did not edit
the brief: it is not mine.

## Advisory notes

- The pool page's new text has no browser check. U or CI should look at it at phone width.
- `admit_operation` and `serve_ahead` are now functions for tests only, kept so that older tests compile unchanged.
- `HOLD_AFTER_MILLIS` is a plain constant, not the macro pair the brief describes (F's deviation, with its reason). The behaviour is the same.
