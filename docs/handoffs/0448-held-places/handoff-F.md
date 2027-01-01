# Handoff-F: Phase 5 - Runners that keep a place GitHub gives no answer about (#448)

**Date:** 2027-01-01
**Branch:** issue-0448-held-places
**Issue:** #448

This was a workflow run, so nobody was asked to confirm the table before the work started.

## Round 2: S's rework (the runner's name on the pool's Overview)

One production file changed: `src/features/runners/runner-row.tsx`. S's test finding is T's and is still open (see "Tests that look wrong").

The marked row now goes by its own width (a CSS container query), not the window's, so the pool's properties panel counts. Parts come in this order as the row gets wider, each only when what came before it and a name of 21 characters fit:

| From a row content width of | The marked row shows |
|---|---|
| (always) | name, mark as text under it; machine from a 640 px window on, as before |
| 38.5rem | mark as a badge |
| 46.5rem | platform badge |
| 51rem | pool (Runners page only) |
| 60rem | repository column |
| 65rem | CI platform badge ("GitHub") |
| 71rem | "persistent" badge |

Measured in the built console, pixels shown of pixels needed for the name:

| Page, name | 1024 | 1100 | 1280 | 1366 | 1440 |
|---|---|---|---|---|---|
| Overview, `pool-a-7f3c`, before | 0/79 | 25/79 | 0/79 | 41/79 | 79/79 |
| Overview, `linux-docker-7f3c9b02`, before | 0/151 | 33/151 | 0/151 | 53/151 | 103/151 |
| Runners, `linux-docker-7f3c9b02`, before | 123/151 | 151/151 | 134/151 | 151/151 | 151/151 |
| Both pages, both names, now | full | full | full | full | full |

The name is also full at 320, 360, 639, 640, 700, 767, 768, 900, 1023, 1279, 1536 and 1920 px, and for a persistent runner at all of these. The machine name is no longer cut at any of them.

Ordinary rows: both pages are pixel-identical to a build of the previous commit at 360, 640, 768, 1024, 1100, 1280, 1366 and 1440 px.

The sections below cover both rounds.

## What was done

- `crates/gridops-core/src/per_run.rs`: two SQL macros beside `github_gives_no_answer!`. `github_gives_no_answer_since!` gives the time of the earliest standing mark; `keeps_an_unanswered_place!` is the whole rule for "holds a place". The existing macro expands to the same SQL as before; its condition on the events is now an internal arm (`@marks`) that the time shares.
- `crates/gridops-core/src/fleet/limits.rs`: `unanswered_places`, the count and the earliest mark for one pool. Read only.
- `crates/gridops-api/src/fleet/profiles.rs`: `silentRunners` on `CapacityRead`, `null` with a warning in the log when it can't be read.
- `crates/gridops-api/src/resources.rs`: `unansweredPlaceHeld` and `unansweredSince` for each runner in the list.
- `src/features/runners/held-place.tsx` (new): the three steps, the mark's badge, and the mark as plain text.
- `src/features/runners/runner-row.tsx`: the mark on the row, which parts a marked row shows at which width (round 2), the notice with the steps in the details panel.
- `src/features/runner-pools/pool-events.tsx`: the two titles, the line under the first event, the dialog with the steps.
- `src/features/fleet/fleet-profile-section.tsx`, `src/features/fleet/admin-contracts.ts`: the notice on the pool's page, the "unknown" sentence, the schema.
- `src/features/operations/operations.functions.ts`: the two optional fields of `Runner`.
- `docs/per-run-runners.md`: "Clear a runner GitHub gives no answer about" (how to spot one, the steps, why nothing clears it). The sentence that said an administrator can remove it by hand now links there.
- `docs/fleet-api.md`: "Places held by runners GitHub gives no answer about".
- `CHANGELOG.md`: one entry at the end of Unreleased, Added.

## Design decisions

- **One rule for the count and the list.** Both use `keeps_an_unanswered_place!`, so the pool's number and the row marks can't drift apart (A's finding 3). It uses `EXISTS` on a held allocation, so a runner on nested resource domains counts once (finding 1).
- **The list's boolean comes from the time.** The query returns one column, the mark's time for a runner that holds a place and NULL otherwise. The two JSON fields are made from it, so they are always set together.
- **A marked row goes by its own width (round 2).** Alternatives: letting the mark shrink, which cuts off the words the row is there to say; other window widths for the Overview, which ties the row to the page it is on. Only marked rows are containers, so ordinary rows keep their classes and their look. The widths are in one table, `rowParts`, beside the ordinary row's.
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

- **A marked row leaves parts out until they fit** (the table in "Round 2"). The wireframe's B1 draws the row "wide" with the platform and "GitHub" badges; it looks so from a window of about 1320 px on the Runners page and 1615 px on the pool's Overview. On the Overview at 1280 px the row has the name, the mark, the machine and the heartbeat. The details panel has every part.
- **On the Overview at 1024 and 1100 px the mark is the line under the name,** as on a phone (B2): the list is 474 and 550 px wide there, too narrow for a name and the badge. The wireframe has this line only below `sm`.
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

npm run build (with tsc)    clean      (round 2)
npm run lint                clean      (round 2)
npx vitest run              803 passed (80 files)   (round 2)
npx playwright test         258 passed              (round 2)
```

The Rust results are from round 1; round 2 changes no Rust code.

Not run: the whole `gridops-reconciler` suite and the other test programs of `gridops-core` and `gridops-api`; CI runs them.

I looked at screenshots: the rows, the details and the Events at 360 px in light, the dialog at 360 px in dark, the rows and the Events at 640 to 1280 px, and the pool's settings at 1280 px. T's screenshots can be made again with `GRIDOPS_MOBILE_SHOTS`; mine were scratch and are not kept. In round 2 I looked at the marked row on the Overview at 640 to 1536 px and on the Runners page at 1024 and 1280 px.

## Evidence appendix

`docs/handoffs/0448-held-places/evidence.md`

## Tests that look wrong (for T)

S's finding 2, not changed by F: `tests/a11y/held-places.spec.ts:20` says "at every width" but opens only `/runners`. It needs the name check on `/runner-pools/<pool>` at 1024 and 1280 px too, and a 21-character name on both pages would hold the smaller cut. Two hints:

- On the old code the name has no width at 1024 and 1280 px, which Playwright calls hidden. `open` with `ready: text=<name>` then already fails at those sizes; waiting for the mark, or opening at a wide size first, makes the failure say what is wrong.
- The name's box is as wide as the longest line under it, so compare `scrollWidth` with `clientWidth`, as the test does now, and also require a width above 0 (an element with no width can report both as 0 when it is not laid out).

## Known issues

- A name longer than about 21 characters, or a long machine name, can still be cut right above one of the widths in the table, as on ordinary rows. The name keeps most of its room; it does not go to 0.
- S's advisory stands: the Overview lists the newest 25 runners only, as before this story.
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
