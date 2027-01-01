# Handoff-S: Phase 8 - a job that needs the room of several runners is placed within a bound (#477)

**Date:** 2027-01-01
**Branch:** issue-0477-large-request-bound
**Issue:** #477
**Handoff-T reviewed:** `docs/handoffs/0477-large-request-bound/handoff-T-green.md` (and `handoff-T-red.md`)
**Handoff-A reviewed:** `docs/handoffs/0477-large-request-bound/handoff-A.md`, `handoff-A-dup.md`
**Handoff-F reviewed:** `docs/handoffs/0477-large-request-bound/handoff-F.md`
**Operator-facing report:** [`phase-8-0477-large-request-bound-report.html`](../phase-8-0477-large-request-bound-report.html)

## Verdict

**ADVISORY-HOLD.** The code, tests, docs and page pass. The one defect is in the brief, which no build stage can fix by itself.

- **Defect:** lines 91 and 93 of `docs/handoffs/0477-large-request-bound/brief.md` name a build machine (inside a settings file name) and
  paths under a home directory. Commits `1a24deae` and `d8590391` of this branch hold that wording. The repository is public (checked).
  The branch is not on the remote yet (checked), so a pass here would lead to its publication with the pull request.
- **Convention violated:** the brief's own rule that every file of the change, handoffs included, uses neutral words only; and the
  pipeline's rule that a handoff names no home-directory path. T-green and A-dup reported it; it is still there.
- **Proposed fix:** reword the two lines, then rewrite the unpushed branch so that no commit holds the old wording (no force push is
  needed). The operator or the orchestrator also decides how the run resumes, since a rewrite changes the commit ids.
- **Why not REWORK:** F's work matches the spec. The wording is upstream of F, and a new commit on top would leave it in the history.

No other change is required for this story. Once the two lines and the history are dealt with, this audit's result on the product is PASS,
provided the code is unchanged.

## A precondition
Confirmed: A returned PASS on the plan (round 2) and PASS at the anti-duplication gate.

## T precondition
Confirmed: T reported no blocking issue for F. Its one note to the orchestrator is the defect above.

## Visual-diff-tool precondition
Confirmed: headless Playwright from the project's `node_modules`, and ImageMagick. Nothing was installed.

## Visual diff results

The pool Configuration page, served by the development server, with the project's recorded browser-test API and a made-up queue answer.
The only page change is one entry of the reason map, so the reference is the same page given a reason code it does not know, which renders
the base commit's text. Images are in `docs/handoffs/0477-large-request-bound/screenshots/cycle-1/`.

| Viewport | Pixels different | Delta % | Diff PNG | Composite |
|---|---|---|---|---|
| 1280x800 | 81845 | 7.99% | `t3-pool-settings-1280-diff-20270101.png` | `t3-pool-settings-1280-composite-20270101.png` |
| 768x1024 | 106760 | 13.58% | `t3-pool-settings-768-diff-20270101.png` | `t3-pool-settings-768-composite-20270101.png` |
| 360x800 | 62820 | 21.81% | `t3-pool-settings-360-diff-20270101.png` | `t3-pool-settings-360-composite-20270101.png` |

### Per-section delta description

The deltas are above 5%, so every contributing section is accounted for:

- **Waiting warning** (all widths): the new sentence that rule 8 of the brief asks for; the box grows by 20 px (1280, 768) and 60 px
  (360). Intended. DELTA.
- **Page above the warning:** 0 pixels differ. MATCH.
- **Page below the warning:** the same content moved down. Lined up again, and without the fixed Save bar, 38 (1280, content column),
  38 (768) and 3 (360) pixels differ. MATCH.

No sideways scroll and no clipped text. The accessibility scan reports the same two rules with and without the change
(`label-content-name-mismatch`, `region`), so neither comes from this story. The console errors (a duplicate React key, requests the
recording does not answer) also appear in both.

## Spec compliance

| Requirement | Compliant | Checked |
|---|---|---|
| Issue box 1: a test shows a large request overtaken in every pass and placed within the bound | YES | `a_large_request_is_placed_an_hour_and_four_ended_runners_later` |
| Issue box 2: at most one machine held, none while the request fits elsewhere | YES | one `Option<Hold>` per slice; the due platform is tried before any hold; tests for both |
| Brief 1, platform is (profile, pool), interactive is ordinary | YES | `Platform`, `is_runner` |
| Brief 2, wait table, quiet rows, refresh without waiting for the lock | YES | quiet rows are left out on read and deleted in the same write as the refresh |
| Brief 3, due after one hour | YES | a plain constant instead of the macro pair; F records the reason |
| Brief 4 and 5, one at a time, the due platform's turn first, one try per distinct request | YES | the machine is the closest over all distinct requests, not that of the first (plan review W-14, recorded by F) |
| Brief 6, shortfall, persistent room left out, 5 minute grace, fitting but busy machine held | YES | `shortfall`, `consider`, `serve_due` |
| Brief 7, only pool runners held back, reason order | YES | `keeps_back`, order of reasons in `evaluate` |
| Brief 8, reason in the three places | YES | both docs and the page map |
| Brief 9, the hold ends by itself | YES | admission, quiet row, no eligible machine |
| Brief 10, known limits named | YES | `docs/fleet-api.md`, comments in `given_up.rs` |
| Migration `0071` as specified; rollback note | YES | `STRICT`, composite foreign key, index on the held machine |
| Every file of the change uses neutral words | **NO** | `brief.md` lines 91 and 93 (see Verdict) |

## Quality audit
| Area | Result | Notes |
|------|--------|-------|
| API consistency | PASS | No endpoint change; one new queue reason |
| Error handling | PASS | A busy database skips the upkeep of the table; other errors go up |
| UI/UX match to spec | PASS | Text is accurate; long on a phone |
| Accessibility | PASS | Text only; the scan is unchanged by the story |
| Architecture gate | PASS | A and A-dup; no conflict with this audit |
| Code organization | PASS | One child module; two functions are now for tests only |
| Security | PASS | No new input; values are bound |
| Performance | PASS | One more read per slice; the whole queue is read only while a platform is due |
| Visual regression | PASS | See above |
| Naming consistency | PASS | `held`, `wait`, `shortfall` used the same way in code, table and docs |
| Test quality (`testing/test-quality.md` section 7) | PASS | Behaviour is asserted through placements, held machine and stored reason; RED was shown for the 25 first tests. The test added in T-green was not run without the code it guards; by reading, it fails there |

## Scope check
F delivered the brief's file list, with no over- or under-delivery. The base has moved by two commits that add no migration; a trial merge
is clean.

## Advisory notes
- `an_interactive_platform_is_held_back_as_well` mostly repeats the signal of the first and ninth cases; it guards a named rule, so it may
  stay.
- The page's sentence could be shorter for phones, for example without its last clause.
- `admit_operation` and `serve_ahead` are test-only functions in a production module (also A-dup warning 3).
- The development server generated the ignored `src/routeTree.gen.ts` in the worktree during this audit.
- The task text's build prefix was refused by the run's hook; the prefix the hook named was used for the captures.
