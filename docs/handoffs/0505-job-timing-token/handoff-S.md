# Handoff-S: Phase 8 - Read-only token right for CI job timing (#505)

**Date:** 2027-01-01
**Branch:** issue-0505-job-timing-token
**Issue:** #505
**Handoff-T reviewed:** `docs/handoffs/0505-job-timing-token/handoff-T-green.md` (and `handoff-T-red.md`)
**Handoff-A reviewed:** `docs/handoffs/0505-job-timing-token/handoff-A.md` (and `handoff-A-dup.md`)
**Handoff-F reviewed:** `docs/handoffs/0505-job-timing-token/handoff-F.md`
**Operator-facing report:** [`phase-8-job-timing-token-report.html`](phase-8-job-timing-token-report.html)

## Verdict

**ADVISORY-HOLD.** The only reason is an audit precondition (CANNOT-AUDIT on the release's terms). Nothing in the code, the
issue or the brief needs to change, and no blocking finding was found.

- Defect: the role document of this run's release (`<release>/workflow/spec-auditor.md`, precondition 3) requires the
  `mcp__Claude_in_Chrome__*` tools on a web project. This session does not have them.
- Convention: the headless-first rule. The built-in definition of this role says headless Playwright is enough, but also says
  the release's role document governs where the two differ. The release's document was followed. The change of that rule
  (Aftersight #5511, commit 35b4eacd87) is not in this release.
- Proposed fix: the operator records on #505 that headless Playwright evidence is accepted (as was done on #502), then this
  audit runs again. Or the run moves to a release that holds that commit.
- Why not REWORK: there is nothing for F or T to change.

The checks below were all done, so that the decision needs no new work. They are supporting evidence until the precondition is
met or lifted.

## A precondition

Confirmed: A returned PASS (plan round 2, and the anti-duplication gate).

## T precondition

Confirmed: T-green reported PASS with zero blocking issues.

## Browser and visual-diff preconditions

- Claude in Chrome tools: **not available** (the reason for the hold).
- Headless Playwright and ImageMagick `compare`: available and used.

## Visual diff results (headless)

Builds of the head and of the base commit 6c1c2f78, served by `vite preview`, with the API answered from
`tests/a11y/api-fixtures.json`, page `/settings/api-tokens`. The page scrolls inside the app shell, so each width was captured
twice: at the required viewport (top of page) and at 3200 px height (all of the page). Files are in `screenshots/cycle-1/`.

| Viewport | Pixels different, top of page | Pixels different, whole page | Delta % of the 3200 px capture | Diff PNG | Composite |
|---|---|---|---|---|---|
| 360x800 | 0 | 57,357 | 4.98% | `t3-tokens-360-diff.png` | `t3-tokens-360-composite.png` |
| 768x1024 | 0 | 58,225 | 2.37% | `t3-tokens-768-diff.png` | `t3-tokens-768-composite.png` |
| 1280x800 | 0 | 58,225 | 1.42% | `t3-tokens-1280-diff.png` | `t3-tokens-1280-composite.png` |

### Per-section delta

- **Scope list, all widths: DELTA, wanted.** One new last row, `timing:read`, as #505 asks (F documents it). The fieldset grows
  by one row and its divider (1029 px from 897 at 360; 749 from 657 at 768 and 1280), and what follows moves down by that much.
- **Everything else: MATCH.** Control: with the new row removed from the page, the 360 capture equals the base (0 pixels at 2%
  fuzz). At 768 and 1280 the removal leaves what follows 1 px lower; shifted back by 1 px, 928 and 2 pixels differ.

### Behaviour of the new switch (360 light, 1280 dark)

Tab from `fleet:recover` reaches it; Space turns it on; its name is `timing:read`. Creating with no scope shows "Choose at
least one scope."; with this one the request sends `["timing:read"]` and the dialog names it. No console error, no failed
request, no sideways scroll. Axe reports one `region` notice on a top bar, the same on the base.

## Spec compliance (#505)

| Requirement | Checked | Compliant |
|---|---|---|
| 401 with nothing; 403 naming the scope without it; 403 for an owner who is not an administrator | handler, `boundary.rs` (one exact-scope check), tests | YES |
| 200 with exactly the fields | response types, OpenAPI, whole-answer test | YES |
| `jobs` equals both histogram sums and agrees with health on managed runners | the fold in `timing.rs`, shared-database test | YES |
| Read of this route only; writes refused | route marker, route walk test | YES |
| Existing tokens gain nothing; health's answer unchanged | diff of the generic cache: same times, stale rule, log and timeout texts; `computed_at` equals the old `generated_at` | YES |
| Bad or empty window, unknown parameter: 400 naming `1h`, `24h`, `7d` | handler, test | YES |
| 503 on failure or over 2 s; 30 s cache per window | `health.rs`, tests (503 only, which #505 allows) | YES |
| Form and contract list it last; parses and serializes; unknown refused | headless run, tests | YES |
| Documented in the four places; no migration | diff read | YES |
| No private names or real tokens | diff and commit messages read | YES (the pull request body is not written yet) |

**Open item from the brief, for whoever writes the pull request body:** it must carry the heading "Files that decide who may
read" with `crates/gridops-core/src/api_tokens.rs`, `crates/gridops-api/src/fleet/boundary.rs`,
`crates/gridops-api/src/fleet/mod.rs` and `crates/gridops-api/src/fleet/job_timing.rs`. The diff of the first three only adds
lines.

## Quality audit

| Area | Result | Notes |
|---|---|---|
| API consistency | PASS | Same envelope, window words and admin rule as health |
| Error handling | PASS | 400, 401, 403 and 503 as documented |
| UI/UX match to spec | PASS | One switch, last, with a plain description |
| Accessibility | PASS | Keyboard reach and name checked; T's `test:a11y` pass is relied on |
| Architecture gate | PASS | A: PASS twice; no conflict with it |
| Code organization | PASS | No dead code or TODO in the diff |
| Security | PASS | Own marker, `require_admin`, pool ids and counts only, no other token path |
| Performance | PASS | 30 s cache and 2 s limit; the cost of `window_rows` for this route was not measured |
| Visual regression | PASS (headless) | See above; held only for the precondition |
| Naming consistency | PASS | `timing:read`, `job-timing`, `poolId` as in #505 |
| Test quality (`testing/test-quality.md` section 7) | PASS | 13 Rust and 2 web tests, each with its own behaviour; no delete or merge finding. The suite was not run again; T-green's results are relied on |

## Scope check

F delivered the scope of #505. The extra file, `docs/design/fleet-health.md`, describes the trait that gained a method.

## Advisory notes

1. `GET /api/v1/fleet/enrollments/{enrollment_id}` demands `fleet:read` while the route table says `fleet:enroll`. It is older
   than #505 and needs its own issue (T's finding).
2. The three notes of `handoff-A-dup.md` stand; none blocks.
3. The scope switches' descriptions are not linked to the switches for screen readers. This is older than #505.
4. The build-environment prefix in this phase's task text was refused by the guard hook, which named the prefix of another
   plugin install. The hook's prefix was used.
