# Handoff-S: Phase 9, round 2 - Runners that keep a place GitHub gives no answer about (#448)

**Date:** 2027-01-01
**Branch:** issue-0448-held-places
**Issue:** #448
**Handoff-T reviewed:** `docs/handoffs/0448-held-places/handoff-T-green.md` (round 2)
**Handoff-A reviewed:** `docs/handoffs/0448-held-places/handoff-A.md` (and `handoff-A-dup.md`, round 2)
**Handoff-F reviewed:** `docs/handoffs/0448-held-places/handoff-F.md` (with "Round 2"; also `handoff-D.md`, `handoff-U.md`)
**Operator-facing report:** [`phase-9-held-places-report.html`](phase-9-held-places-report.html)

**Verdict: PASS.** Both points of round 1 are closed: the marked runner's name is whole on the pool's Overview, and a test holds it.

## A precondition

Confirmed: A returned PASS on the plan and on the round 2 anti-duplication gate.

## T precondition

Confirmed: T-green round 2 reported no blocking issue.

## Visual-diff-tool precondition

Confirmed: headless Playwright and ImageMagick `compare` are present and were used, under the run's process guard.

- "Reference" is the console built from `6c1c2f78` (without this story). "Live" is the console built from `dcdac870`. Both got the same made-up answers (`tests/a11y/api-fixtures.json` with the edits of `tests/a11y/held-places.ts`). No API server was driven by this audit; U round 2 drove the real one.
- For the pool settings, the captures are the window scrolled to the capacity block, which lies below the fold.

## Visual diff results

Images are `screenshots/cycle-2/t3-<scene>-<width>-{live,reference,diff,composite}-20270101.png`. Heights are 800, 1024 and 800 for 360, 768 and 1280.

| Scene | 360 | 768 | 1280 |
|---|---|---|---|
| runners-ordinary | 0 px, 0.00% | 0 px, 0.00% | 0 px, 0.00% |
| overview-ordinary | 0 px, 0.00% | 0 px, 0.00% | 0 px, 0.00% |
| settings-zero (no held place) | 0 px, 0.00% | 0 px, 0.00% | 0 px, 0.00% |
| runners-marked | 1,310 px, 0.45% | 1,572 px, 0.20% | 1,572 px, 0.15% |
| overview-marked | 19,698 px, 6.84% | 49,904 px, 6.35% | 11,183 px, 1.09% |
| panel-marked | 138,051 px, 47.93% | 130,484 px, 16.59% | 132,032 px, 12.89% |
| settings-held | 148,043 px, 51.40% | 226,548 px, 28.81% | 204,669 px, 19.99% |
| activity-held | 7,367 px, 2.56% | 8,183 px, 1.04% | 8,699 px, 0.85% |

The ordinary scenes have no images in the handoff directory, since they are identical.

### Per-section delta description

| Section | Difference | Documented | Status |
|---|---|---|---|
| Marked row, Overview and Runners page | New mark; some badges, and on the Overview the repository column, give way to the name | F "Round 2" and "Deviations", U | DELTA, accepted |
| Pool settings | New warning with the steps; content below moves down | brief, wireframe A1/A2 | DELTA |
| Event lines | Two titles in words, one added line with the steps behind a button | brief, wireframe C, handoff-D | DELTA |
| Details panel | New warning with the steps above the list | brief, wireframe B3 | DELTA |
| Rows without the mark; settings with no held place | none | | MATCH |

The differences above 5% are the additions the brief asks for, plus the content they push down.

## The round 1 defect

The name of a marked row, measured on the built console at 28 widths from 320 to 2560 px, on the Runners page and the pool's Overview:

- A 21-character name and an 11-character name are whole at every width on both pages, for an ephemeral runner; the 21-character name also for a persistent one.
- The mark shows exactly once at every width. No page scrolls sideways and the row menu stays inside the row.
- Round 1 measured 0 px on the Overview at 1024 and 1280.

Accepted departure from wireframe B1: the row shows the platform and "GitHub" badges later than the "wide" drawing suggests. The name and the mark are what the brief asks the row to show, and the details panel has the rest.

## Spec compliance

| Requirement | Compliant | Notes |
|---|---|---|
| 1. Core read: count and earliest standing mark, read only, no migration, uses the #434 rule | YES | One shared condition; a placement with two allocations counts once |
| 2. `silentRunners` on the capacity `GET`, 0 and `null`, `null` when unreadable, documented | YES | `PUT` unchanged |
| 3. Runners list marks those runners with the time | YES | `unansweredPlaceHeld`, `unansweredSince` |
| 4. Pool page: count, since when, steps | YES | |
| 4. Row and details: the mark, the held place, the steps | YES | The round 1 gap is closed. The row's label says the place is held; the steps are one click away, in the panel |
| 4. Events in words, extra line, link to the steps | YES | A dialog stands for the link (handoff-D question 2) |
| 5. One text of the three steps; runbook says how to spot one and why nothing clears it | YES | |
| Nothing stops or removes a runner; no row changes; no machine command | YES | The diff adds no write and no command; T's test holds it |
| `fleet-api.md`, `per-run-runners.md`, one CHANGELOG entry | YES | Only additions in `fleet-api.md` and the CHANGELOG |
| No existing capacity, room or scheduling rule changes; keep-away files untouched | YES | The existing macro expands as before |

Server code and documents are unchanged since the round 1 audit.

## Quality audit

| Area | Result | Notes |
|---|---|---|
| API consistency | PASS | Follows `emptyPlaces` and the list's ISO times |
| Error handling | PASS | An unreadable count is `null` and shown as unknown |
| UI/UX match to spec | PASS | |
| Accessibility | PASS | axe on the five marked scenes at three widths: reference and live report the same findings with the same counts, so none is new. The details open by Enter |
| Architecture gate | PASS | No conflict with A |
| Code organization | PASS | The row's widths are in one small table beside the ordinary ones |
| Security | PASS | No new route or input |
| Performance | PASS | Indexed lookups per runner; the container query is on marked rows only |
| Visual regression | PASS | Screens without a held runner are identical |
| Naming consistency | PASS | "silent" stays out of the visible text |
| Test quality | PASS | The width test is now one test per page with a 21-character name; T showed both fail on the old row. Each names one behavior and fails alone. In proportion; nothing to delete or merge |

## Scope check

F delivered the brief's scope, no more. The rework changed one production file, `src/features/runners/runner-row.tsx`.

## Verdict

PASS. All acceptance criteria are met and the quality is acceptable. Ready for O to commit. The Rust and console test suites were not run again here; T's results stand.

## Advisory notes

- A marked runner with a failure reason has its name cut from 1024 px on (at worst 69 of 151 px, Overview at 1200). The reason's width still follows the window (`lg:block`), as before this story, and rows without the mark are cut by it too (down to 32 of 151 px at 1024); at some wide windows (1615 and 1680 px on the Overview) only the marked row is cut. The details panel has the whole name.
- A long machine name (29 characters tried) can cut a marked row's name at some widths, never below 101 of 151 px. A name over about 21 characters can still be cut (F's known issue).
- The pool's Overview lists only the newest 25 runners, as before this story. A held runner tends to be old, so in a larger pool "Show the pool's runners" may not show it. A possible follow-up.
- The badge's click and tooltip are pointer only. A keyboard user gets the same time and steps by opening the row.
- `docs/fleet-api.md` lists what does not count but does not name a runner that is out of service or deleted.
- The 5-minute event `runner.github_unanswered` still shows as "runner.github unanswered" (outside this story, noted by F).
