# Handoff-T-green: Phase 7, round 2 - Runners that keep a place GitHub gives no answer about (#448)

**Date:** 2027-01-01
**Branch:** issue-0448-held-places
**Issue:** #448
**Handoff-F reviewed:** `docs/handoffs/0448-held-places/handoff-F.md` (with "Round 2")
**Handoff-S reviewed:** `docs/handoffs/0448-held-places/handoff-S.md`
**Handoff-T-red:** `docs/handoffs/0448-held-places/handoff-T-red.md`

**Verdict: PASS.** GREEN, no blocking issue. S's two points are closed: F's row keeps the name, and a test now holds it.

## Test repaired in this round

S's finding, which F listed under "Tests that look wrong": the width test said "at every width" but opened only `/runners`, with an 11-character name, so it passed with the defect.

- `tests/a11y/held-places.spec.ts`: "the mark leaves the runner's name readable at every width on ..." is now two tests, one for the Runners page and one for the pool's Overview. Each checks 360, 640, 768, 1024, 1100, 1280 and 1366 px: the mark shows once, and the name has a width and is not cut off. The page opens at 1920 px, so that a name squeezed to nothing fails on the assertion and not while the page loads.
- `tests/a11y/held-places.ts`: the made-up runner's name is now 21 characters (`linux-docker-7f3c9b02`), and the pool page's path is exported.

### The new tests fail on the row as it was before the rework

Run in a throwaway copy with `src/features/runners/runner-row.tsx` from `b3aaf7dd` and the new tests: both fail with `the name is cut off at 1024 px`; the spec's other two tests pass. With soft assertions, to see every failing width:

| Page | Widths that fail on the old row |
| --- | --- |
| Runners | 1024, 1280 |
| Pool Overview | 1024, 1100, 1280, 1366 |

On F's row both tests pass.

## GREEN confirmation

All run under the process guard, on F's round-2 commit plus the test change above.

| Command | Result | F reported |
| --- | --- | --- |
| `npm run build`, `npm run lint`, `tsc --noEmit` | clean | clean |
| `npx vitest run` | 803 passed, 80 files | same |
| `npx playwright test` | 259 passed | 258 (one test is now two) |
| `cargo fmt --check` | clean | clean |
| `cargo clippy -p gridops-core -p gridops-api --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` | clean | clean |
| `cargo test -p gridops-api --test fleet_http --locked` | 247 passed, 1 ignored | same |
| `cargo test -p gridops-api --bins --locked` | 241 passed, 4 ignored | same |
| `cargo test -p gridops-core --test fleet_queue_eligibility --locked` | 26 passed | same |
| `cargo test -p gridops-core --lib --locked -- fleet per_run` | 392 passed, 3 ignored | same |
| `cargo test -p gridops-reconciler --locked -- unanswered` | 23 passed | same |

The whole `gridops-reconciler` suite and the other test programs of `gridops-core` and `gridops-api` were not run: the brief asks for targeted binaries, and CI runs the rest.

The mutations of the first round (the SQL rule, the notices, the badge's click) were not repeated: round 2 changed only which parts of a marked row show at which width.

## Extra check of F's width table (a probe, not part of the suite)

The name's width was read on both pages at every 4th pixel from 320 to 1920, with the 21-character name:

- Ephemeral and persistent runners: no settled width cuts the name. On the Overview the sweep read 0 px at 1024 and 1028. That is while the page re-lays out from a phone width: the row is 24 px wide for a moment, and 199 of 199 px 1.5 s later. Opened at those widths, or resized from a wide window, the name is full.
- A marked runner with a failure reason: the name is cut from 1024 px on (see the advisory notes).

## Tier 1 results

| Check | Expected | Actual | Result |
| --- | --- | --- | --- |
| Build (console, Rust of the changed crates) | compiles | compiles | PASS |
| Format, clippy, ESLint, `tsc`, `git diff --check` | clean | clean | PASS |
| Existing tests | pass | pass (table above) | PASS |
| Server starts, API smoke | the capacity answer and the runners list answer | `fleet_http` starts the API and reads both over HTTP | PASS |

## Tier 2 results

| Check | Method | Result |
| --- | --- | --- |
| Coverage of the criteria | table below | PASS |
| Test quality and proportion | each width test names one page and fails alone; one test became two, none added beside them | PASS |
| Ordinary rows stay as they are | read the diff: an ordinary row has the same utility classes as before; F also compared screenshots | PASS |
| Types | `tsc` clean; no `any` in the round-2 change | PASS |
| Error handling, data integrity, API contract, security, migration | round 2 touches no server code; the first round's results stand, and their tests pass again | PASS |
| Keep-away files | round 2 changes one production file, `runner-row.tsx` | PASS |

## Acceptance criteria status

| Criterion | Status | Backed by |
| --- | --- | --- |
| Count and earliest time; 0 and `null` without | PASS | `the_capacity_answer_counts_...`, `a_token_reads_and_sets_...` |
| No place held, answered or busy: not counted | PASS | `the_capacity_answer_counts_...` |
| The runners list marks those and only those | PASS | `the_runners_list_marks_...` |
| Count and time on the pool's page, mark on row and details, words in Events, steps | PASS | `tests/held-places.test.ts`, `held-places.spec.ts` (now also the Overview row), the `#448` screens in `mobile.spec.ts` |
| Nothing stops or removes a runner; no row changes, no machine command | PASS | `showing_silent_runners_changes_no_row_and_sends_no_machine_a_command` |
| `fleet-api.md`, `per-run-runners.md`, CHANGELOG | PASS | unchanged since the first round; the steps test for the runbook's list |
| No existing capacity, room or scheduling rule changes | PASS | the runs above with existing tests untouched; CI runs the rest |

## Blocking issues

None.

## Advisory notes

- A marked row's failure reason still shows from the window's `lg` width (`runner-row.tsx`, `lg:block`), not from the row's width, so it shares the squeeze with the name: in the sweep the name got as little as 54 of 151 px on the Overview. I expect few held runners to have one (the fleet code records it on an in-service runner when its placement fails; I did not trace every writer), and this rule is the same on ordinary rows as before this story. The details panel has the name and the reason. No test covers it.
- A name longer than 21 characters can still be cut (F's known issue).
- The "GitHub" and platform badges show later than the wireframe's "wide" suggests on the Overview (F's stated departure).
- `evidence.md` has three more entries, for what the Overview test relies on.
