# Handoff-S: Phase 9 - Runners that keep a place GitHub gives no answer about (#448)

**Date:** 2027-01-01
**Branch:** issue-0448-held-places
**Issue:** #448
**Handoff-T reviewed:** `docs/handoffs/0448-held-places/handoff-T-green.md`
**Handoff-A reviewed:** `docs/handoffs/0448-held-places/handoff-A.md` (and `handoff-A-dup.md`)
**Handoff-F reviewed:** `docs/handoffs/0448-held-places/handoff-F.md` (and `handoff-D.md`, `handoff-U.md`)
**Operator-facing report:** [`phase-9-held-places-report.html`](phase-9-held-places-report.html)

**Verdict: REWORK.** On the pool's Overview tab the marked runner's name is not shown at 1024 and 1280 px.

## A precondition

Confirmed: A returned PASS on the plan and on the anti-duplication gate.

## T precondition

Confirmed: T-green reported no blocking issue.

## Visual-diff-tool precondition

Confirmed: headless Playwright and ImageMagick `compare` are present and were used.

- "Reference" is the console built from `6c1c2f78` (ahead of this story). "Live" is the console built from this branch. Both got the same made-up API answers (`tests/a11y/api-fixtures.json` plus the new fields). No running API server was driven; the API rests on T's `fleet_http` tests.
- The approved wireframe is compared side by side in the report, not pixel by pixel (it is low-fi).
- The build-environment prefix of the run context was refused by a hook, so the captures ran without a prefix, in the run's temp folder. The images the report shows are copied to `screenshots/cycle-1/`.

## Visual diff results

Whole-page captures, reference against live. Images are `screenshots/cycle-1/t3-<scene>-<width>-{live,reference,diff,composite}-20270101.png` (for `settings-held`, a window around the capacity block).

| Scene | 360 | 768 | 1280 |
|---|---|---|---|
| runners-ordinary | 0 px, 0.00% | 0 px, 0.00% | 0 px, 0.00% |
| settings-zero (no held place) | 0 px, 0.00% | 0 px, 0.00% | 0 px, 0.00% |
| runners-marked | 1,310 px, 0.45% | 1,572 px, 0.20% | 1,622 px, 0.16% |
| overview-marked | 78,173 px, 17.08% | 102,571 px, 11.15% | 12,407 px, 1.21% |
| panel-marked | 169,052 px, 53.73% | 131,022 px, 16.66% | 132,082 px, 12.90% |
| settings-held | 384,991 px, 19.48% | 473,531 px, 15.60% | 636,656 px, 12.53% |
| activity-held | 7,367 px, 2.56% | 8,183 px, 1.04% | 8,699 px, 0.85% |

### Per-section delta description

| Section | Difference | Documented | Status |
|---|---|---|---|
| Marked row, pool Overview, 1024 and 1280 | The runner's name has no width; the machine name is a sliver | No | **REWORK** |
| Marked row, other places | New mark; two badges hidden below their widths | F, U | DELTA |
| Pool settings notice | New callout and steps; content below moves down | brief, wireframe A1/A2 | DELTA |
| Event lines | Two titles in words, one added line | brief, wireframe C | DELTA |
| Details panel | New warning with the steps above the list | brief, wireframe B3 | DELTA |
| Ordinary rows; settings with no held place | none | | MATCH |

The differences above 5% are the additions the brief asks for, plus the content they push down.

## The defect

The width of the runner's name on the marked row (pixels shown of pixels needed):

| Page, name | 1024 | 1100 | 1280 | 1366 | 1440 |
|---|---|---|---|---|---|
| Overview, `pool-a-7f3c`, before | 63/79 | 79/79 | 79/79 | 79/79 | 79/79 |
| Overview, `pool-a-7f3c`, this branch | **0/79** | **25/79** | **0/79** | **41/79** | 79/79 |
| Overview, `linux-docker-7f3c9b02`, this branch | **0/151** | **33/151** | **0/151** | **53/151** | 103/151 |
| Runners page, `linux-docker-7f3c9b02`, this branch | 123/151 | 151/151 | 134/151 | 151/151 | 151/151 |

- The Overview's list shares the window with the properties panel, so at 1280 px it is about 730 px wide. `src/features/runners/runner-row.tsx:143-144` hides badges by the window's width, and the new mark (line 149) does not shrink, so the name (line 136) takes all of the squeeze.
- This is the page that the pool notice's "Show the pool's runners" link opens. The steps say to use Delete runner in the runner's menu, and the row does not say which runner it is.
- The wireframe's B1 covers "Runners page and the pool's Overview" and shows the name beside the mark.
- T's width test and U's width walk looked at the Runners page only.

## Spec compliance

| Requirement | Compliant | Notes |
|---|---|---|
| 1. Core read: count and earliest standing mark, read only, no migration, uses the #434 rule | YES | One shared macro; a placement with two allocations counts once |
| 2. `silentRunners` on the capacity `GET`, 0/`null`, `null` when unreadable, documented | YES | `PUT` unchanged |
| 3. Runners list marks those runners with the time | YES | `unansweredPlaceHeld`, `unansweredSince` |
| 4. Pool page: count, since when, steps | YES | |
| 4. Row and details: the mark, the held place, the steps | **NO** | Holds in the panel and on the Runners page; the Overview row loses the runner's name |
| 4. Events in words, extra line, link to the steps | YES | A dialog stands for the link (handoff-D question 2) |
| 5. One text of the three steps; runbook says how to spot and why nothing clears | YES | |
| Nothing stops or removes a runner; no row changes; no machine command | YES | Diff adds no write and no command; no non-GET request in the captures |
| `fleet-api.md`, `per-run-runners.md`, one CHANGELOG entry | YES | |
| No existing capacity, room or scheduling rule changes; keep-away files untouched | YES | Existing macro expands as before; one expected `GET` body updated |

## Quality audit

| Area | Result | Notes |
|---|---|---|
| API consistency | PASS | Follows `emptyPlaces` and the list's ISO times |
| Error handling | PASS | Unreadable count is `null` and shown as unknown |
| UI/UX match to spec | FAIL | The defect above |
| Accessibility | PASS | axe: the `target-size` and `definition-list` findings are the same before and after; none new. The dialog takes and returns focus |
| Architecture gate | PASS | No conflict with A |
| Code organization | PASS | |
| Security | PASS | No new route or input |
| Performance | PASS | Indexed lookups per runner |
| Visual regression | FAIL | Ordinary screens are identical; the marked Overview row fails |
| Naming consistency | PASS | "silent" is kept out of the visible text |
| Test quality | FAIL | One gap: `tests/a11y/held-places.spec.ts:20` says "at every width" but opens only `/runners` with an 11-character name, so it passes with this defect. The other tests name one behavior each and are in proportion; nothing to delete or merge |

## Scope check

F delivered the brief's scope, no more.

## Verdict

REWORK. The following is needed before commit:

1. **Production** (`src/features/runners/runner-row.tsx`): the marked row must keep the runner's name readable on the pool's Overview tab as well as on the Runners page, at least at 1024, 1100, 1280 and 1366 px. Make the row respond to the room it has rather than to the window's width alone, for example by letting the mark or the other badges give way before the name does, or by a container query. Ordinary rows stay as they are.
2. **Test** (`tests/a11y/held-places.spec.ts`): extend the name check to the pool's Overview (`/runner-pools/<pool>`) at 1024 and 1280 px. It must fail on the current code. A 21-character name on both pages would also hold the smaller cut on the Runners page.

## Advisory notes

- The pool's Overview lists only the newest 25 runners and has no paging (as before this story). A held runner tends to be old, so in a larger pool the "Show the pool's runners" link may not show it. The operator may want this as a follow-up.
- The badge's click and tooltip are pointer only. A keyboard user gets the same time and steps by opening the row.
- `docs/fleet-api.md` lists what does not count but leaves out a runner that is out of service or deleted.
- Handoff-D's approval line for the wireframe is still the placeholder.
- The Rust and console test suites were not run again here; T's results stand.
