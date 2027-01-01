# Handoff-S: Phase 8 - a job that needs the room of several runners is placed within a bound (#477), third audit

**Date:** 2027-01-01
**Branch:** issue-0477-large-request-bound
**Issue:** #477
**Handoff-T reviewed:** `docs/handoffs/0477-large-request-bound/handoff-T-green.md` (and `handoff-T-red.md`)
**Handoff-A reviewed:** `docs/handoffs/0477-large-request-bound/handoff-A.md`, `handoff-A-dup.md`
**Handoff-F reviewed:** `docs/handoffs/0477-large-request-bound/handoff-F.md` (with its fix round for change #510)
**Operator-facing report:** [`phase-8-0477-large-request-bound-report.html`](../phase-8-0477-large-request-bound-report.html)

## Verdict

**PASS.** The issue's two boxes are met and the work matches the brief. The fix round for change #510 changed nothing in the story's
behaviour. Ready to commit.

## What changed since the second audit, and what was checked

- Master (`8b090b31`) was merged in. Against that base the branch holds only this story's changes. In `CHANGELOG.md` the branch adds
  only the two #477 entries. Master added no migration, so `0071` keeps its number.
- One test edit: the table count in the migration test of `crates/gridops-core/src/db.rs` is now 84, and the test names
  `fleet_room_waits`. The migration adds exactly one table.
- Master has moved again since that merge, by one commit that changes only the review workflow and its settings. A trial merge is clean.
- The lines added by every commit that is only on the branch, and their messages, were searched for machine, place and account names,
  home-directory paths and addresses. The only hit is the loopback address in the screenshot data.
- The change's description already says `Closes #477`, as the brief asks.

## A precondition
Confirmed: A returned PASS on the plan (round 2) and PASS at the anti-duplication gate, also for the fix round.

## T precondition
Confirmed: T reported PASS and no blocking issue for the fix round.

## Visual-diff-tool precondition
Confirmed: headless Playwright from the project's `node_modules`, and ImageMagick. Nothing was installed.

## Visual diff results

The pool Configuration page with the project's recorded browser-test API and a made-up queue answer. The only page change is one entry
of the reason map, so the reference is the same page given a reason code it does not know, which renders the base commit's text.

This round the page was built and served by the preview server on the merged tree. Live against reference, both from this round:

| Viewport | Pixels different | Delta % | Pixels different above the warning |
|---|---|---|---|
| 1280x800 | 83607 | 8.16% | 0 |
| 768x1024 | 109286 | 13.90% | 0 |
| 360x800 | 63161 | 21.93% | 0 |

Against the committed captures of the first audit this round's captures differ by 27628 to 53679 pixels: text is drawn slightly
differently (line ends move by a few pixels, and one wrap at 1280 moves by a word). The page's own source is unchanged since those
captures. The likely cause is the built page instead of the development server; this was not confirmed. The committed diff and
composite images in `screenshots/cycle-1/` stay as the report's pictures, and this round's captures were not kept:

| Viewport | Diff PNG | Composite |
|---|---|---|
| 1280x800 | `t3-pool-settings-1280-diff-20270101.png` | `t3-pool-settings-1280-composite-20270101.png` |
| 768x1024 | `t3-pool-settings-768-diff-20270101.png` | `t3-pool-settings-768-composite-20270101.png` |
| 360x800 | `t3-pool-settings-360-diff-20270101.png` | `t3-pool-settings-360-composite-20270101.png` |

### Per-section delta description

The deltas are above 5%, so every contributing section is accounted for:

- **Waiting warning** (all widths): the new sentence that rule 8 of the brief asks for; the box is 20 px taller at 1280 and 768 and
  60 px taller at 360. Intended. DELTA.
- **Page above the warning:** 0 pixels differ. MATCH.
- **Page below the warning:** the same content moved down. MATCH.

No sideways scroll and no clipped text at the three widths. The console shows as many errors with the new code as with the unknown one
(2 each in this setup). The accessibility scan of the first audit (same two rules with and without the change) was not repeated.

## Spec compliance

The production code is the same as in the second audit. It was read again against the brief.

| Requirement | Compliant | Checked |
|---|---|---|
| Issue box 1: a test shows a large request overtaken in every pass and placed within the bound | YES | `a_large_request_is_placed_an_hour_and_four_ended_runners_later` |
| Issue box 2: at most one machine held, none while the request fits elsewhere | YES | one `Option<Hold>` per slice; the due platform is tried before any hold |
| Brief 1, platform is (profile, pool), interactive is ordinary | YES | `Platform`, `is_runner` |
| Brief 2, wait table, quiet rows, refresh without waiting for the lock | YES | quiet rows are left out on read and deleted in the same write as the refresh |
| Brief 3, due after one hour | YES | a plain constant instead of the macro pair; F records the reason |
| Brief 4 and 5, one at a time, the due platform's turn first, one try per distinct request | YES | the machine is the closest over all distinct requests (plan review W-14, recorded by F) |
| Brief 6, shortfall, persistent room left out, 5 minute grace, fitting but busy machine held | YES | `shortfall`, `consider`, `serve_due` |
| Brief 7, only pool runners held back, reason order | YES | `keeps_back`, order of reasons in `evaluate` |
| Brief 8, reason in the three places | YES | both docs and the page map |
| Brief 9, the hold ends by itself | YES | admission, quiet row, no eligible machine |
| Brief 10, known limits named | YES | `docs/fleet-api.md`, comments in `given_up.rs` |
| Migration `0071` as specified; rollback note | YES | `STRICT`, composite foreign key, index on the held machine |
| Every file of the change uses neutral words | YES | see the search above |

## Quality audit
| Area | Result | Notes |
|------|--------|-------|
| API consistency | PASS | No endpoint change; one new queue reason |
| Error handling | PASS | A busy database skips the upkeep of the table; other errors go up |
| UI/UX match to spec | PASS | Text is accurate; long on a phone |
| Accessibility | PASS | Text only |
| Architecture gate | PASS | A and A-dup; no conflict with this audit |
| Code organization | PASS | One child module; `admit_operation` and `serve_ahead` are for tests only |
| Security | PASS | No new input; values are bound |
| Performance | PASS | One more read per slice; the whole queue is read only while a platform is due |
| Visual regression | PASS | See above |
| Naming consistency | PASS | `held`, `wait`, `shortfall` used the same way in code, table and docs |
| Test quality (`testing/test-quality.md` section 7) | PASS | Behaviour is asserted through placements, held machine and stored reason; RED was shown for the 25 first tests. The test added in T-green was not run without the code it guards. The count edit of this round is the existing schema guard, not a new test |

## Scope check
F delivered the brief's file list, plus two small edits that follow from it (a sentence in `docs/per-run-runners.md` from the plan
review, and a test comment that named the old behaviour). The fix round added only the merge and the test count. No under-delivery.

## Advisory notes
- `an_interactive_platform_is_held_back_as_well` mostly repeats the signal of the first and ninth cases; it guards a named rule, so it may
  stay.
- The page's sentence could be shorter for phones, for example without its last clause.
- `admit_operation` and `serve_ahead` are test-only functions in a production module (also A-dup warning 3).
- The full suites and the browser tests were not run locally in this round; CI runs them on the pushed head.
