# Handoff-T-red: Phase 4 - a job that needs the room of several runners is placed within a bound (#477)

**Date:** 2027-01-01
**Branch:** issue-0477-large-request-bound
**Brief / wireframe reviewed:** `docs/handoffs/0477-large-request-bound/brief.md` (as amended), `handoff-A.md` (round 2). Wireframe: N/A.

## A precondition

Confirmed: A returned PASS on the plan in round 2. W-13, W-14, W-15, W-16 and W-17 are built into the tests.

## Tests authored

The rule is tested in `crates/gridops-core/src/fleet/admission_room_tests.rs` (new, mounted in `admission_tests.rs` as `room_tests`).
Tier: integration on the real migrated database through `run_scheduling_slice`, as the neighbouring admission tests. Nothing cheaper sees
the order, the rows and the lock together. The fleet is two machines (`A`, `B`) of eight small places; a large request needs four.

| Test | Brief case | Pins |
|---|---|---|
| `a_large_request_is_placed_an_hour_and_four_ended_runners_later` | 1, 2, 8 | The issue. Small requests take each place at 10 to 57 minutes. From 60 minutes three places are kept, and the large request is placed with the fourth. Then the machine is open again. |
| `one_machine_is_held_the_one_closest_to_fitting` | 3 | Smaller shortfall is held, the other machine serves as before; the hold moves when the other comes closer. |
| `what_a_machine_lacks_most_decides_how_close_it_is` | 3 | Largest shortfall over the axes and the whole domain path; free memory below zero. |
| `of_two_waiting_platforms_the_older_holds_and_the_other_after_it` | 4, W-17 | One hold; after the older is placed the younger holds in the same slice. |
| `a_platform_no_machine_can_be_held_for_is_passed_over` | 4, 7, W-13 | Request larger than any machine, pool paused, pool at its maximum: the younger one is held for and served. |
| `nothing_is_held_when_the_large_request_fits_another_machine` | 5 | Placed elsewhere at once; the held machine is open in the same slice; no wait row stays. |
| `a_platform_that_got_a_place_waits_a_new_hour` | 6, B-3b | The admission ends the wait; the next request's wait begins in the same slice and is a full hour. |
| `a_platform_that_was_quiet_waits_a_new_hour` | 6, B-8 | More than 30 minutes quiet: the quiet row goes before `seen_at` is refreshed. |
| `room_of_persistent_runners_is_not_waited_for` | 7, B-5 | The machine with more free room but too many persistent runners is not held; with two such machines nothing is. |
| `a_request_that_only_the_hold_keeps_waiting_says_so` | 9 | `machine_held_for_a_larger_request` on both rows, ahead of a full machine's reason; a busy machine that is not held, a request that does not fit and a full pool keep their own reasons. |
| `a_slice_over_work_a_hold_keeps_waiting_needs_no_write_lock` | 10, W-16 | No wait for a lock another writer holds, with a refresh of `seen_at` due; the next slice does the refresh. |
| `the_wait_of_a_request_that_was_refused_before_begins` | 10, B-3b | A request whose reason is already stored still starts its wait. |
| `a_refusal_for_room_counts_and_a_machine_that_can_not_take_it_does_not` | 15, W-13 | The wait starts although the last candidate is `capability_unverified`; that machine is not held, though it has more room. |
| `a_fix_sandbox_is_not_held_back_and_is_no_wait` | 11, W-15 | A sandbox uses the held machine; its refusal starts no wait and its admission ends none. |
| `an_interactive_platform_is_held_back_as_well` | 11, B-7 | Held back like any other. |
| `the_wait_for_room_comes_before_the_first_pool_and_a_due_turn` | 12 | A first pool is held back; the room wait goes before an older #461 due turn; without a wait the #461 order stands. |
| `a_hold_outlives_the_time_until_the_pool_asks_again` | 13, B-1 | Request gone for 4 minutes: the machine stays shut, and the new request gets the room. |
| `a_hold_ends_when_nobody_asks_again` | 13 | Open again within 28 minutes, also when the request is still queued but its runner is gone. |
| `a_machine_with_room_that_is_still_preparing_is_held` | 14, B-2 | Held with shortfall 0; the large request has the room when the prepare ends, ahead of an older small one. |
| `an_outdated_request_does_not_speak_for_its_platform` | 16, B-6 | The next request decides the hold and is placed. |
| `a_request_asked_again_does_not_move_the_hold_to_a_fuller_machine` | W-14 | Two repositories on two machines: the hold stays where more room gathered. |
| `a_request_outside_the_slice_has_its_hold_and_its_turn` | rule 2 | Works with a scan limit of 1. |

Others:

| Test | File | Pins | Tier |
|---|---|---|---|
| `a_platform_has_one_wait_for_room_and_it_goes_with_the_platform` | `crates/gridops-core/tests/fleet_schema.rs` | Table of migration `0071`: columns, one row per platform, both foreign keys, cascade on the platform. | schema |
| `a_pool_that_waits_for_room_is_deleted_with_its_wait` | `crates/gridops-core/tests/pool_delete.rs` | `delete_pool` removes the pool's wait and no other pool's (case 11). | integration |
| `says that a machine is kept for a larger request ...` | `tests/fleet-waiting-reason.test.ts` (new) | Rule 8: the pool page explains the reason. | component (jsdom) |

One comment changed in a test file, no code: `per_run_runner_tests/one_for_one.rs`, the note on #477 now names the rule (W-18).

## RED confirmation

Run under the run's build guard:

```
cargo test --locked --no-fail-fast -p gridops-core --lib --test fleet_schema --test pool_delete -- room_tests wait_for_room waits_for_room
npx vitest run tests/fleet-waiting-reason.test.ts --maxWorkers=2
```

22, 1, 1 and 1 failed; none passed. Every failure is an assertion on the missing rule, none an import or setup error. First failing line of each:

| Test | Got | Wanted |
|---|---|---|
| `a_large_request_is_placed_...` | `"small@A"` eleven times | six `"small@A"`, `"", "", "", "large@A"`, `"small@A"` |
| `one_machine_is_held_...` | `["small@B", "small@A", "small@B"]` | `["small@A"]` |
| `what_a_machine_lacks_most_...` | `["small@B"]` | `[]` |
| `of_two_waiting_platforms_...` | `["small@A", "small@B"]` | `["small@B"]` |
| `room_of_persistent_runners_...` | `["small@A", "small@A", "small@B"]` | `["small@A", "small@A"]` |
| `a_fix_sandbox_...` | `["small@A", "sandbox@A"]` | `["sandbox@A"]` |
| `the_wait_for_room_comes_before_...` | `["first@A"]` | `[]` |
| `a_hold_outlives_...` | `["small@A", "small@A"]` | `[]` |
| `a_machine_with_room_that_is_still_preparing_...` | held: `[]` | held: `["large@A"]` |
| `a_platform_that_got_a_place_...`, `the_wait_of_a_request_...`, `a_refusal_for_room_counts_...` | no wait recorded | the wait of `large` |
| the other ten of `room_tests` | `["small@A"]` | `[]` |
| `a_platform_has_one_wait_...` | no columns | the five columns |
| `a_pool_that_waits_...` | `the waits for room are recorded` (false) | true |
| web | text contains `No machine can take it yet.` | it does not |

**The later steps of each test.** A test stops at its first failed assertion, so I ran `room_tests` once more with assertions that only
print (a temporary edit, undone). On the code as it is every setup step works: no SQL or constraint error, and the small requests are
really placeable. The only stop was the lock test's own read of the missing table.

**Not shown:** that all 25 can pass together with the rule in place. I checked that by reading only, since the brief forbids a copy of the
repository to sketch the rule in. If F finds two that contradict each other or the brief, it comes back to me.

**Neighbours are green:** 71 tests of `fleet::admission`, 17 of `fleet_schema`, 9 of `pool_delete`. `cargo fmt --check` and eslint pass.

**Not run: clippy.** The shared compile cache on the build machine fails (`Failed to create temp dir`): its server holds the temp folder of
another run that has ended. The run's guard does not allow a build without the cache, and I did not restart a server other runs use.
F has to run clippy, and may meet the same error in any build; lint errors in the test files come back to me. `tsc` reports 81 errors,
none under `tests/`; the ones I looked at are routes that need the generated, ignored `src/routeTree.gen.ts`, which this worktree lacks.

## For F

1. **The clock.** The tests do not use a test-only entry with a given `now`. They move the stored times into the past
   (`waiting_since`, `seen_at`, the intents' `created_at`), which is the same to a rule that reads `now` once per slice. This way they compile,
   and fail on behaviour, before the seam exists. Keep the seam of the brief (`now` read once in `run_slice`, passed down); leave the test-only
   entry out, as nothing would call it.
2. **The table** must be as in the brief: `profile_id`, `pool_id` (`TEXT NOT NULL`, primary key in that order), `waiting_since`, `seen_at`
   (`INTEGER NOT NULL`), `held_host_id` (`TEXT`, references the machine). `held_host_id` is set only on the row that holds.
3. A place given in a platform's turn counts in `SliceReport::admitted`; `slice()` checks it in every test.
4. The grace is pinned as a range: shut after 4 minutes, open within 28. The brief allows more than 5 minutes if the reconcile pass needs it.
5. No test: a refresh at most once a minute, the query plan of the queue read, the docs (W-18, W-19). I check them in Phase 6.

## Ready for F

Confirmed: RED is valid. F may implement against these tests.
