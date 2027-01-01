# Handoff-F: Phase 5 - Runners that keep a place GitHub gives no answer about (#448)

**Date:** 2027-01-01
**Branch:** issue-0448-held-places
**Issue:** #448

This was a workflow run, so nobody was asked to confirm the table before the work started.

## What was done

- `crates/gridops-core/src/per_run.rs`: two SQL macros beside `github_gives_no_answer!`. `github_gives_no_answer_since!` gives the time of the earliest standing mark; `keeps_an_unanswered_place!` is the whole rule for "holds a place". The existing macro expands to the same SQL as before; its condition on the events is now an internal arm (`@marks`) that the time shares.
- `crates/gridops-core/src/fleet/limits.rs`: `unanswered_places`, the count and the earliest mark for one pool. Read only.
- `crates/gridops-api/src/fleet/profiles.rs`: `silentRunners` on `CapacityRead`, `null` with a warning in the log when it can't be read.
- `crates/gridops-api/src/resources.rs`: `unansweredPlaceHeld` and `unansweredSince` for each runner in the list.
- `src/features/runners/held-place.tsx` (new): the three steps, the mark's badge, and the mark as plain text.
- `src/features/runners/runner-row.tsx`: the mark on the row, the notice with the steps in the details panel.
- `src/features/runner-pools/pool-events.tsx`: the two titles, the line under the first event, the dialog with the steps.
- `src/features/fleet/fleet-profile-section.tsx`, `src/features/fleet/admin-contracts.ts`: the notice on the pool's page, the "unknown" sentence, the schema.
- `src/features/operations/operations.functions.ts`: the two optional fields of `Runner`.
- `docs/per-run-runners.md`: "Clear a runner GitHub gives no answer about" (how to spot one, the steps, why nothing clears it). The sentence that said an administrator can remove it by hand now links there.
- `docs/fleet-api.md`: "Places held by runners GitHub gives no answer about".
- `CHANGELOG.md`: one entry at the end of Unreleased, Added.

## Design decisions

- **One rule for the count and the list.** Both use `keeps_an_unanswered_place!`, so the pool's number and the row marks can't drift apart (A's finding 3). It uses `EXISTS` on a held allocation, so a runner on nested resource domains counts once (finding 1).
- **The list's boolean comes from the time.** The query returns one column, the mark's time for a runner that holds a place and NULL otherwise. The two JSON fields are made from it, so they are always set together.
- **The row's badge opens the details by lifted state.** The badge has to lie above the row's details button to show its tooltip, so it would swallow the click. `RunnerRow` now holds whether the panel is open, and the badge's `onClick` sets it. Alternative: let the pointer through the badge, which loses the tooltip.
- **The line under an event is a row of its own in the event's row group,** not part of the clickable row. A click in it, or in the dialog opened from it, then can't reach the row's `onClick`, and no `stopPropagation` is needed.
- **The scope cap was considered and no split proposed.** This is more than six files and several surfaces. It is one feature whose plan A passed as a whole, and T's RED suite spans all of it; a split would leave RED tests committed without their code.

## Reuse / extend-vs-new

Extended, as the brief names them: `github_gives_no_answer!`, the pool reads in `fleet/limits.rs`, `CapacityRead` beside `emptyPlaces`, the runners list, `RunnerLimit`, `RunnerRow`, `PoolEventTable`, `humanizeEvent`. `Callout`, `Badge`, `Tooltip` and `Dialog` are the existing ones.

New: `held-place.tsx`, which A's finding 9 asks for. Three features show the steps, and a file that imports from no other feature avoids a circle between `runners` and `runner-pools`.

`RUNNERS_BY_MACHINE` and `UNANSWERED_RUNNERS` are unchanged.

## Architecture notes for A

- Two new exported macros and one new public function in `gridops-core`. Additive fields in two answers. No route, type registration, migration, event or dependency.
- `crates/gridops-api/src/fleet/mod.rs`, `crates/gridops-reconciler/**`, the health files and the API token files are untouched.
- `PUT .../capacity` and its audit entry don't have the new field.
- Every lookup of the new pool query uses an existing index (checked with `EXPLAIN QUERY PLAN` on the migrated schema). The list evaluates the same conditions once per runner it shows.
- `humanizeEvent` also serves the dashboard's Activity list, which now shows the two titles too, as finding 8 intends.

## Deviations from spec / wireframe

- **On a marked row the "GitHub" badge shows only from 1280 px, and the platform badge (such as "Linux · x64") only from 768 px.** The wireframe's B1 draws both at "wide", and from 1280 px it looks so. In between, the new badge left the runner's name no room: screenshots showed "poo…" at 640 px and "pool-a-…" at 1024 px. The mark itself names GitHub, and the details panel has both values. Ordinary rows are as before.
- The mark has the warning dot, not the triangle (handoff-D allows either).

## Tier 1 self-check (incl. tests now GREEN)

```
cargo fmt --check                                                                clean
cargo clippy -p gridops-core -p gridops-api --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl   clean (CI's flags)

cargo test -p gridops-api --test fleet_http --locked                             247 passed, 1 ignored
  held_places::the_capacity_answer_counts_the_places_silent_runners_hold_and_since_when             ok
  held_places::the_runners_list_marks_the_silent_runners_that_hold_a_place_and_only_those           ok
  held_places::silent_runners_that_cannot_be_read_are_unknown                                       ok
  held_places::showing_silent_runners_changes_no_row_and_sends_no_machine_a_command                 ok
  pool_capacity::a_token_reads_and_sets_the_pool_counts_and_the_change_is_audited                   ok
cargo test -p gridops-api --bins --locked                                        241 passed, 4 ignored
cargo test -p gridops-core --test fleet_queue_eligibility --locked               26 passed
cargo test -p gridops-core --lib --locked -- fleet per_run                       392 passed, 3 ignored
cargo test -p gridops-reconciler --locked -- unanswered                          23 passed

npm run build (with tsc)    clean
npm run lint                clean
npx vitest run              803 passed (80 files), tests/held-places.test.ts among them
npx playwright test         257 passed, the 14 of this story among them
```

Not run: the whole `gridops-reconciler` suite and the other test programs of `gridops-core` and `gridops-api`; CI runs them.

I looked at screenshots: the rows, the details and the Events at 360 px in light, the dialog at 360 px in dark, the rows and the Events at 640 to 1280 px, and the pool's settings at 1280 px. T's screenshots can be made again with `GRIDOPS_MOBILE_SHOTS`; mine were scratch and are not kept.

## Evidence appendix

`docs/handoffs/0448-held-places/evidence.md`

## Tests that look wrong (for T)

None.

`tests/a11y/held-places.spec.ts` checks that the mark is visible at 700 px, but no test checks that the runner's name can still be read beside it. That is the fault I found by eye (see the deviation above). A check at 640 and 1024 px would hold it.

## Known issues

- The badge's tooltip and the notices give the time of the mark, not of the first failed question, which was about 10 minutes earlier (none earlier for a suspended installation). The approved copy says it so.
- The pool's count shows only to administrators and only while fleet execution is on for the pool, as handoff-D's open question 1 accepts. The marks on the rows show to everybody who sees the runner.

Noticed, outside this story: the 5-minute event `runner.github_unanswered` still shows as "runner.github unanswered" in the Events.

## Files changed

- CHANGELOG.md
- crates/gridops-api/src/fleet/profiles.rs
- crates/gridops-api/src/resources.rs
- crates/gridops-core/src/fleet/limits.rs
- crates/gridops-core/src/per_run.rs
- docs/fleet-api.md
- docs/per-run-runners.md
- src/features/fleet/admin-contracts.ts
- src/features/fleet/fleet-profile-section.tsx
- src/features/operations/operations.functions.ts
- src/features/runner-pools/pool-events.tsx
- src/features/runners/held-place.tsx (new)
- src/features/runners/runner-row.tsx
