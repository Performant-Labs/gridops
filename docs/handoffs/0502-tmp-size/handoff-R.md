# Handoff-R: Phase 8 - Pool setting for the size of the in-memory /tmp (#502)  (combined review, fourth round)

**Date:** 2026-12-29
**Branch:** issue-0502-tmp-size
**Issue:** #502
**Diff base:** ffdd0de3   **Diff head:** ddac77b8
**Reuse map:** none in `docs/handoffs/0502-tmp-size/brief.md`; its "Where to look" list was used
**Handoff-T reviewed:** `docs/handoffs/0502-tmp-size/handoff-T-green.md`
**Handoff-F reviewed:** `docs/handoffs/0502-tmp-size/handoff-F.md`
**Operator-facing report:** [`phase-8-tmp-size-report.html`](phase-8-tmp-size-report.html)
**Verdict:** PASS

## Summary

**PASS. No blocking finding.** F extended the #394 setting (same save function, fit rule, refusal, audit entry and form section) and built
no parallel path. The work matches the brief's eight acceptance criteria, with one reading of AC4 to confirm on the pull request
(finding 1).

The browser evidence is headless Playwright, not the Chrome tools this role names, which are not available here. A comment on #502
(2026-12-29 20:19 MST (Baja), by a repository member) records that the operator accepts this, and that the open design questions stand as
implemented, to be confirmed on the pull request. This review relies on that record. The comment was posted under the account this run's
`gh` uses, so GitHub alone does not show who typed it. The merge is manual, so the operator can still object on the pull request.

## What changed since the third round

- Only `docs/handoffs/0502-tmp-size/handoff-U.md`: U walked the screen again and reports PASS.
- No file outside `docs/handoffs/` changed since `bd99f907`, the T-green head. The remote `master` is still at `ffdd0de3`. T-green's
  results and the first round's captures therefore still apply.
- I read the production diff, the story's tests, the save function and the form section again. The three warnings stand. One wording note
  is added under "Advisory notes".

## T precondition

Confirmed: T-green reports PASS with no blocking issue. Its one failing test (a lock-timing test under `fleet_health`) is in code this diff
does not touch.

## Findings

| # | Tag | Severity | File:line | Finding | Required change |
|---|---|---|---|---|---|
| 1 | spec | warn | `crates/gridops-core/src/fleet/targets.rs:786` | AC4 says a save is refused when the size is over half of memory. A supplied size over half is accepted and stored while the option is off; turning it on is then refused until it fits. This is D's open question 3 with its recommended answer. No test pins either reading. | None to land. Confirm on the pull request. If AC4 is meant literally, refuse a supplied size over half also while off, and add the test. |
| 2 | drift | warn | `crates/gridops-core/src/fleet/targets.rs:792` | A size change moves every listed platform's revision also while the option is off, so waiting runners are asked for again although their command does not change. The function's rule is that a revision moves only when something actually changes. API only: the web form sends no size while off. | Follow-up: `let tmp_resized = in_memory_tmp && tmp_mib != stored_tmp_mib;`. Turning the option on already moves the revision. |
| 3 | spec | warn | `src/features/fleet/fleet-profile-section.tsx:283` | No test guards the reset of the size field to the server's answer after a save. | Follow-up: in `tests/pool-in-memory-tmp.test.ts`, type a size, turn the switch off, save, and assert the field shows the stored size. |

## Spec compliance

| Requirement | Checked | Compliant |
|---|---|---|
| AC1 stored with the pool, new migration | `migrations/0070_in_memory_tmp_size.sql`, nullable column on `runner_pools` | YES |
| AC2 existing pools unchanged, 1024 when unset | NULL reads as `DEFAULT_IN_MEMORY_TMP_MIB`; `config_json` gains no key | YES |
| AC3 `PUT` accepts, keeps when left out; `GET` returns | `save_pool_fleet`, `pool_fleet` | YES |
| AC4 zero and over half refused, field named | 0 always; over half while on; `inMemoryTmpMib` | YES, see finding 1 |
| AC5 a runner placed later gets the size; no agent change | `effective_configuration`; no agent file in the diff | YES |
| AC6 no place still assumes 1024 | admission fit and command use the pool's size; the only fixed 1024 left for this setting is the default (Rust, and the web client's) | YES |
| AC7 screen field and audit event | both rows rendered; `inMemoryTmpMib` in the audit metadata | YES |
| AC8 API docs, OpenAPI, CHANGELOG | read in the diff, including the changed refusal field and the rollback steps | YES |

## Quality audit

| Area | Result | Notes |
|------|--------|-------|
| API consistency | PASS | Optional field, left out keeps the value, as its neighbours. The changed refusal field is in the changelog. |
| Error handling | PASS | A refusal returns before the transaction commits; the web shows field and callout messages. |
| UI/UX match to spec | PASS | The wireframe's states rendered; U found the same. |
| Accessibility | PASS | From the first round: Space toggles the switch and Tab reaches the size field; the error is linked by `aria-describedby`; no axe violation targets a new control. The violations present are the same kinds as on the base build. |
| Architecture gate | PASS | No duplication. `FieldError` was moved to `fleet-ui.tsx` instead of copied. The admission lookup of the pool column is a correlated subquery, as that query already uses. Finding 2 is the only drift. |
| Code organization | PASS | Small helpers beside the existing `pool_in_memory_tmp`. |
| Security | PASS | `u32` input, bound parameter, same route and checks. |
| Performance | PASS | One lookup by primary key per candidate row. |
| Visual regression | PASS | Headless Playwright, accepted on #502. Table below. The project's VR setup has no baselines for this screen. |
| Naming consistency | PASS | `in_memory_tmp_mib` / `inMemoryTmpMib` in every layer. |
| Test quality | PASS | Each new test names a behaviour and asserts results. The web test's three over-half cases each reach the error through a different input (size, memory, switch). The HTTP refusal loop repeats two of core's cases at a dearer tier, inside one test; not worth a change. Finding 3 is the one gap. |

## Visual diff results (visual / web projects only)

The captures are the first round's, from headless Chromium (Playwright), with the API answered from `tests/a11y/api-fixtures.json` and the
profile edited per state. The reference is a build of the base commit, not the low-fi wireframe. They were not taken again, as no
production file has changed.

| Viewport | Settings section: pixels changed | Section delta | Left after cutting out the two new rows | First screenful delta |
|---|---|---|---|---|
| 360x800 | 11863 | 2.55% | 123 | 0.65% |
| 768x1024 | 12287 | 2.04% | 40 | 0.24% |
| 1280x800 | 12287 | 2.04% | 40 | 0.18% |

- **Section, all widths:** the delta is the two new rows. They are intended (wireframe, AC7, `handoff-F.md`). MATCH.
- **First screenful:** only the build line at the top differs, because the base copy was built outside git. MATCH.
- **States:** off, on, too large, zero, server refusal and saved, at all three widths, "on" and "too large" also in dark. No sideways scroll.
  The only console error beyond the recorded API's own 500 and 404 answers was the 400 that the refusal state provoked.
- Images are in `docs/handoffs/0502-tmp-size/screenshots/cycle-1/`.

## Scope check

F delivered the phase scope. The switch on the screen is new beside the size field; AC7 cannot be met without it. Eight code files is above
the guide of about six; the parts belong to one setting. No agent change, no pool value changed, no deploy.

## Advisory notes

- For the pull request: D's open questions 1 to 3 change behaviour (the new switch, the refusal now naming `inMemoryTmpMib`, and no
  half-of-memory check while the option is off). The comment on #502 says they are to be confirmed there.
- `docs/openapi/gridops-v1.json` says `/tmp` is kept "in memory, out of the runner's own memory limit". That can be read as outside the
  limit, which is the opposite of what happens. "counted against the runner's own memory limit" is unambiguous.
- The web form now sends `inMemoryTmp` on every save, so a page loaded before an API change to it can overwrite that change, as its other
  fields already can.
- Screen changes will keep meeting the browser-tool hold with this setup. If headless Playwright is enough, the role document is worth
  changing.
