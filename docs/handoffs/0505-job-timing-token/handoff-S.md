# Handoff-S: Phase 8 - Read-only token right for CI job timing (#505), round 2

**Date:** 2027-01-01
**Branch:** issue-0505-job-timing-token
**Issue:** #505
**Handoff-T reviewed:** `docs/handoffs/0505-job-timing-token/handoff-T-green.md` (and `handoff-T-red.md`)
**Handoff-A reviewed:** `docs/handoffs/0505-job-timing-token/handoff-A.md` (and `handoff-A-dup.md`)
**Handoff-F reviewed:** `docs/handoffs/0505-job-timing-token/handoff-F.md`
**Operator-facing report:** [`phase-8-job-timing-token-report.html`](phase-8-job-timing-token-report.html)

## Verdict

**PASS.** All acceptance criteria of #505 are met, and no blocking finding was found. One item is still open for the pull
request body (see "Advisory notes", 1).

### The browser precondition, and why round 1's hold is lifted

Read this before merging. It is a departure from the text of this run's release.

- The release's role document (`<release>/workflow/spec-auditor.md`, precondition 3) requires the Claude in Chrome tools. This
  session does not have them. Round 1 held for that reason alone.
- Since then a comment on #505 records a decision of the **coordinating agent, not of the operator**: headless Playwright
  evidence is accepted for this story's UI checks.
- Its basis was checked: Aftersight commit 35b4eacd87 (#5511) is on that repository's main branch. It replaces the Chrome
  requirement with headless Playwright, whose evidence "is enough by itself", and forbids a visible browser. The release this
  run uses does not carry it. The role instructions this session was started with already say the same.
- I accepted that decision. The real browser rendering the precondition asks for was done, headless. The operator approves
  each merge of this repository and can refuse it there.

## A precondition

Confirmed: A returned PASS (plan round 2, and the anti-duplication gate).

## T precondition

Confirmed: T-green reported PASS with zero blocking issues. No production or test file changed after it
(`git diff 9ef87eed HEAD`, handoffs left out, is empty).

## Browser and visual-diff preconditions

- Headless Playwright (Chromium) launched and loaded the page with HTTP 200 on both builds.
- ImageMagick `compare` available.

## Visual diff results

Built again in this round from `HEAD` and from the base commit 6c1c2f78, served by `vite preview`, with the API answered from
`tests/a11y/api-fixtures.json`, page `/settings/api-tokens`. The page scrolls inside the app shell, so each width was captured
at the required viewport and at 3200 px height. All six 3200 px captures differ from round 1's by **0 pixels**, so the files in
`screenshots/cycle-1/` show this round too and were not copied again.

| Viewport | Pixels different, top of page | Pixels different, whole page | Delta % of the 3200 px capture | Diff PNG | Composite |
|---|---|---|---|---|---|
| 360x800 | 0 | 57,357 | 4.98% | `screenshots/cycle-1/t3-tokens-360-diff.png` | `screenshots/cycle-1/t3-tokens-360-composite.png` |
| 768x1024 | 0 | 58,225 | 2.37% | `screenshots/cycle-1/t3-tokens-768-diff.png` | `screenshots/cycle-1/t3-tokens-768-composite.png` |
| 1280x800 | 0 | 58,225 | 1.42% | `screenshots/cycle-1/t3-tokens-1280-diff.png` | `screenshots/cycle-1/t3-tokens-1280-composite.png` |

### Per-section delta

- **Scope list, all widths: DELTA, wanted.** One new last row, `timing:read`, as #505 asks; F documents it. The row is 132 px
  high at 360 and 92 px at 768 and 1280.
- **Above the new row: MATCH** (the first differing pixel is in the new row).
- **Below it: MATCH, moved down by the row's height.** Compared after shifting by that height (2% fuzz): 2 pixels differ at 360
  and at 768. At 1280, 7,245 differ, all in one 13 px strip at the bottom edge of the app frame, which does not move with the
  content.

### Behaviour of the new switch (360 and 768 light, 1280 dark)

Submitting an empty form asks for a name, then for at least one scope. Tab from `fleet:recover` reaches the new switch, Space
turns it on and off, and its accessible name is `timing:read`. Creating sends `["timing:read"]` and the dialog names it. No
console error or warning, no failed request, no sideways scroll. The create answer was a stub with a made-up secret.

## Spec compliance (#505)

| Requirement | Checked | Compliant |
|---|---|---|
| 401 with nothing; 403 naming the scope without it; 403 for an owner who is not an administrator | handler, `boundary.rs`, tests | YES |
| 200 with exactly the fields | response types, OpenAPI, whole-answer test | YES |
| `jobs` equals both histogram sums and agrees with health on managed runners | the fold in `timing.rs`, shared-database test | YES |
| Read of this route only; writes refused | route marker, route walk test | YES |
| Existing tokens gain nothing; health's answer unchanged | diff of the generic cache: same times, stale rule, log and timeout texts; `computed_at` is the same value as before; health's types untouched | YES |
| Bad or empty window, unknown parameter: 400 naming `1h`, `24h`, `7d` | handler, test | YES |
| 503 on failure or over 2 s; 30 s cache per window | `health.rs`, tests (503 only, which #505 allows) | YES |
| Form and contract list it last; parses and serializes; unknown refused | headless run, diff, tests | YES |
| Documented in the four places; no migration | diff read; one row in each of the two route tables of `docs/fleet-api.md`, and a section | YES |
| No private names or real tokens | added lines and handoffs searched, commit messages read | YES (the pull request body is not written yet) |

## Quality audit

| Area | Result | Notes |
|------|--------|-------|
| API consistency | PASS | Same envelope, window words and admin rule as health |
| Error handling | PASS | 400, 401, 403 and 503 as documented |
| UI/UX match to spec | PASS | One switch, last, with a plain description |
| Accessibility | PASS | Keyboard reach and accessible name checked; T's `test:a11y` pass is relied on, axe was not run again |
| Architecture gate | PASS | A: PASS twice; no conflict with it |
| Code organization | PASS | No dead code or TODO in the diff |
| Security | PASS | Own marker, `require_admin`, pool ids and counts only, no other token path |
| Performance | PASS | 30 s cache and 2 s limit; the cost of `window_rows` for this route was not measured |
| Visual regression | PASS | Headless, see above |
| Naming consistency | PASS | `timing:read`, `job-timing`, `poolId` as in #505 |
| Test quality (`testing/test-quality.md` section 7) | PASS | 13 Rust and 2 web tests; no delete or merge finding. The management-route test repeats the core test's sort order, and stays as the only proof that the route accepts the new scope |

The Rust and web suites were not run again in this phase; T-green's results are relied on.

## Scope check

F delivered the scope of #505. The extra file, `docs/design/fleet-health.md`, describes the trait that gained a method.

## Advisory notes

1. **For the pull request body.** The brief requires the heading "Files that decide who may read" with
   `crates/gridops-core/src/api_tokens.rs`, `crates/gridops-api/src/fleet/boundary.rs`,
   `crates/gridops-api/src/fleet/mod.rs` and `crates/gridops-api/src/fleet/job_timing.rs`. The diff of the first three only
   adds lines.
2. `GET /api/v1/fleet/enrollments/{enrollment_id}` demands `fleet:read` while the route table says `fleet:enroll`. It is older
   than #505 and needs its own issue (T's finding).
3. The three notes of `handoff-A-dup.md` stand; none blocks.
4. The "Relay restart" entry of `decisions.md` has a location label in its time stamp. #505's list of private words does not
   name locations, but the repository is public, so the coordinator may want to remove it.
