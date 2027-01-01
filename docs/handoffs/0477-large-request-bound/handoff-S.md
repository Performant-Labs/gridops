# Handoff-S: Phase 8 - a job that needs the room of several runners is placed within a bound (#477), second audit

**Date:** 2027-01-01
**Branch:** issue-0477-large-request-bound
**Issue:** #477
**Handoff-T reviewed:** `docs/handoffs/0477-large-request-bound/handoff-T-green.md` (and `handoff-T-red.md`)
**Handoff-A reviewed:** `docs/handoffs/0477-large-request-bound/handoff-A.md`, `handoff-A-dup.md`
**Handoff-F reviewed:** `docs/handoffs/0477-large-request-bound/handoff-F.md`
**Operator-facing report:** [`phase-8-0477-large-request-bound-report.html`](../phase-8-0477-large-request-bound-report.html)

## Verdict

**PASS.** The issue's two boxes are met, the work matches the brief, and the one defect of the first audit is gone. Ready to commit.

The first audit held the story because lines of the brief were not in neutral words and the branch history held them. Checked now:

- The lines are reworded.
- A search of every line added by every commit from the base to the tip, and of the commit messages, for machine names, home-directory
  paths, place names and account names finds none. The only address found is the loopback address in the screenshot data (commit
  authorship fields are not part of this search's claim).
- The branch is not on the remote, and no ref holds the commits from before the rewrite.
- Between the commit of the first audit and the tip only `brief.md` and `decisions.md` differ. Code, tests, docs and migration are unchanged.

## A precondition
Confirmed: A returned PASS on the plan (round 2) and PASS at the anti-duplication gate.

## T precondition
Confirmed: T reported no blocking issue for F. Its note about the brief's wording is resolved (above).

## Visual-diff-tool precondition
Confirmed: headless Playwright from the project's `node_modules`, and ImageMagick. Nothing was installed.

## Visual diff results

The pool Configuration page, served by the development server, with the project's recorded browser-test API and a made-up queue answer.
The only page change is one entry of the reason map, so the reference is the same page given a reason code it does not know, which renders
the base commit's text.

The page was rendered again in this round. Each capture matches the committed one in `screenshots/cycle-1/` but for 443 to 445 pixels:
the build label in the header (it names the commit) and, at 768 and 1280, 2 pixels below it. The committed images therefore still show the
current page and are not duplicated.

| Viewport | Pixels different | Delta % | Diff PNG | Composite |
|---|---|---|---|---|
| 1280x800 | 81843 | 7.99% | `t3-pool-settings-1280-diff-20270101.png` | `t3-pool-settings-1280-composite-20270101.png` |
| 768x1024 | 106758 | 13.58% | `t3-pool-settings-768-diff-20270101.png` | `t3-pool-settings-768-composite-20270101.png` |
| 360x800 | 62820 | 21.81% | `t3-pool-settings-360-diff-20270101.png` | `t3-pool-settings-360-composite-20270101.png` |

### Per-section delta description

The deltas are above 5%, so every contributing section is accounted for:

- **Waiting warning** (all widths): the new sentence that rule 8 of the brief asks for; the box is 20 px taller at 1280 and 768 and 60 px
  taller at 360. Intended. DELTA.
- **Page above the warning:** MATCH.
- **Page below the warning:** the same content moved down. MATCH.

No sideways scroll and no clipped text at the three widths. The console errors are as many with the new code as with the unknown one (5 each).
The accessibility scan of the first audit (same two rules with and without the change) was not repeated: the page's code is the same.

## Spec compliance

| Requirement | Compliant | Checked |
|---|---|---|
| Issue box 1: a test shows a large request overtaken in every pass and placed within the bound | YES | `a_large_request_is_placed_an_hour_and_four_ended_runners_later` |
| Issue box 2: at most one machine held, none while the request fits elsewhere | YES | one `Option<Hold>` per slice; the due platform is tried before any hold; tests for both |
| Brief 1, platform is (profile, pool), interactive is ordinary | YES | `Platform`, `is_runner` |
| Brief 2, wait table, quiet rows, refresh without waiting for the lock | YES | quiet rows are left out on read and deleted in the same write as the refresh |
| Brief 3, due after one hour | YES | a plain constant instead of the macro pair; F records the reason |
| Brief 4 and 5, one at a time, the due platform's turn first, one try per distinct request | YES | the machine is the closest over all distinct requests, not that of the first (plan review W-14, recorded by F) |
| Brief 6, shortfall, persistent room left out, 5 minute grace, fitting but busy machine held | YES | `shortfall`, `consider`, `serve_due`; the placement snapshot does write `mode` where the query reads it |
| Brief 7, only pool runners held back, reason order | YES | `keeps_back`, order of reasons in `evaluate` |
| Brief 8, reason in the three places | YES | both docs and the page map |
| Brief 9, the hold ends by itself | YES | admission, quiet row, no eligible machine |
| Brief 10, known limits named | YES | `docs/fleet-api.md`, comments in `given_up.rs` |
| Migration `0071` as specified; rollback note | YES | `STRICT`, composite foreign key, index on the held machine |
| Every file of the change uses neutral words | YES | see Verdict |

## Quality audit
| Area | Result | Notes |
|------|--------|-------|
| API consistency | PASS | No endpoint change; one new queue reason |
| Error handling | PASS | A busy database skips the upkeep of the table; other errors go up |
| UI/UX match to spec | PASS | Text is accurate; long on a phone |
| Accessibility | PASS | Text only |
| Architecture gate | PASS | A and A-dup; no conflict with this audit |
| Code organization | PASS | One child module; two functions are now for tests only |
| Security | PASS | No new input; values are bound |
| Performance | PASS | One more read per slice; the whole queue is read only while a platform is due |
| Visual regression | PASS | See above |
| Naming consistency | PASS | `held`, `wait`, `shortfall` used the same way in code, table and docs |
| Test quality (`testing/test-quality.md` section 7) | PASS | Behaviour is asserted through placements, held machine and stored reason; RED was shown for the 25 first tests. The test added in T-green was not run without the code it guards; by reading, it fails there |

## Scope check
F delivered the brief's file list, plus two small edits that follow from it (a sentence in `docs/per-run-runners.md` from the plan review,
and a test comment that named the old behaviour). No under-delivery. The base has moved by two commits that add no migration and touch no
fleet admission code; a trial merge with the current master is clean.

## Advisory notes
- `an_interactive_platform_is_held_back_as_well` mostly repeats the signal of the first and ninth cases; it guards a named rule, so it may
  stay.
- The page's sentence could be shorter for phones, for example without its last clause.
- `admit_operation` and `serve_ahead` are test-only functions in a production module (also A-dup warning 3).
- The brief asks for `Closes #477` in the pull request's description.
