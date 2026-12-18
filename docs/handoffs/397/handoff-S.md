# Handoff-S: Phase 9 - Spec audit: lift a machine's start gate early (#397)

**Date:** 2026-12-18
**Branch:** issue-397-start-gate-lift
**Issue:** #397
**Handoff-T reviewed:** docs/handoffs/397/handoff-T-green.md (and handoff-T-red.md)
**Handoff-A reviewed:** docs/handoffs/397/handoff-A.md (plan review) and docs/handoffs/397/handoff-A-dup.md (anti-duplication gate)
**Handoff-F reviewed:** docs/handoffs/397/handoff-F.md
**Also read:** docs/handoffs/397/handoff-U.md, handoff-D.md, decisions.md, evidence.md, the brief (docs/handoffs/397-brief.md) and the full diff e45d76a..HEAD
**Operator-facing report:** none written. No capture was made, so there is nothing to compare (see below).

## Result: CANNOT-AUDIT (no verdict on the work)

This audit stopped at the browser-tool precondition. The role document says to return CANNOT-AUDIT there and not to fall back to reasoning about the code. The pipeline's answer format has no CANNOT-AUDIT value, so the structured answer carries `ADVISORY-HOLD`: it is the one value that pauses the run without sending F back to work and without passing the story. It does not mean the spec or wireframe is defective, and F's work is not rejected.

## A precondition
Confirmed: A returned PASS on the plan (handoff-A.md, "Verdict: PASS", no block findings) and PASS on the anti-duplication gate (handoff-A-dup.md).

## T precondition
Confirmed: handoff-T-green.md reports every Tier 1 and Tier 2 check green and "Blocking issues: None". U (handoff-U.md) also reports PASS.

## Browser-tool precondition (visual / web project): NOT MET
#397 has a UI surface (a button on the machine page and the machine list, a confirmation, toasts, an events row).

What is missing: the `mcp__Claude_in_Chrome__*` tools are not in this session's tool list. The session has only Read, Write, Bash and the structured-output tool, so `tabs_context_mcp` (with `createIfEmpty: true`) cannot be called and the page cannot be navigated through the browser tool. Nothing was tried and failed; the tools do not exist here.

## Visual-diff-tool precondition
Would hold, but I did not use it because of the stop above:
- Playwright is in the project's `node_modules` (`playwright` and `@playwright/test`), and a Playwright Chromium build is installed in the user's Playwright cache.
- ImageMagick `compare`, `convert` and `magick` are on the PATH.
- Machine state was GREEN.

## Visual diff results
Not produced. No live-versus-reference captures at 360, 768 or 1280, no diff PNGs, no composites, and no HTML report. I did not substitute a prose description of U's screenshots for them.

## What the operator needs to decide
1. **Re-run S in a session that has the Chrome MCP tools.** Then S can do the full audit, including the pixel diffs. Or:
2. **Waive the rendered S check on the record.** The only rendered evidence for this story is U's live walk (handoff-U.md): the real `gridops-api` binary and the built `dist/`, headless Chromium, desktop and 360 px, as an operator and as a read-grant-only member, console clean apart from the expected 403 on the lift route. U compared the screens with the wireframe in words, not by pixel diff. If the operator accepts that as the rendered evidence, O can proceed to the pull request without a further S run.

Whichever the operator picks, one fact bears on the diff: the only visual reference for this story is D's wireframe, "generated low-fi" (handoff-D.md, Mode (a)), and its approval line is still blank. A pixel diff of the real UI against a hand-drawn low-fi page will show a large delta by construction. If S is re-run, the operator should say what to diff against. A before/after capture against master is one useful baseline for the pages and states that have no gate, which should not change at all.

## Observations from the preconditions check (not a verdict, not the audit)
I read the handoffs and the code diff to check the A and T preconditions. I did not run any test, did not render anything, and did not run the test-quality rubric over T's tests, so none of this stands in for the audit.

Matches the brief, from reading the diff:
- The rule is read inside `start_health::start_gate` only (`max(last_success, last_lift)`, `evaluate` unchanged), so the host read, Overview alert, admission, pre-flight and health all use it.
- The event is stored through `audit_and_event` as `fleet.host.start_gate_lifted` (target `host`), and the wire kind is `start_gate_lifted` (`HostEventKindV1::StartGateLifted`, `event_kind()`, zod schema, `eventLabel`).
- `POST /api/v1/fleet/hosts/{host_id}/start-gate/lift` is in `router()` and `TOKEN_SCOPED_ROUTES` (`fleet:operate`) and uses `FleetWriteUser<Operate>` plus `ensure_system_admin`. It returns `200 {status: "lifted" | "not_gated", item}` with no body, no `expectedRevision`, no Idempotency-Key and no revision bump. A machine with no gate records nothing.
- There is no hook from the lift into the health cache (option (a)), and no schema migration.
- The docs follow the brief: both tables and the idempotency table in `docs/fleet-api.md`, the OpenAPI path and the `StartGate` and events descriptions, `fleet-agent.md`, `fleet-automation.md`, and the oracle's simplifications list.

Two places still describe how the gate clears without the lift. Neither is on the brief's "Also update" list. I would expect the audit to treat them as advisory, but that call belongs to the audit:
- `src/features/dashboard/attention-alerts.tsx:20`, the Overview alert's own copy of the "Reconsidered at ..., or sooner if a start on it succeeds." tail. `tests/attention-alerts.test.ts:79` pins that old sentence. U found this live. The machine page now says the longer sentence and the Overview says the shorter one. The shorter one is still true.
- `crates/gridops-core/src/fleet/protocol/query.rs:200-201`, the doc comment on `StartGateReadV1` ("or sooner if a start there succeeds").

## Verdict

CANNOT-AUDIT. No PASS or REWORK is given. The structured answer carries `ADVISORY-HOLD` only to pause the run at S. The operator decides between re-running S with the Chrome MCP tools and waiving the rendered check on the record.

- Defect: not the spec. The session has no Chrome MCP tools, so S cannot meet its own browser-tool precondition.
- Proposed fix: re-spawn S with `mcp__Claude_in_Chrome__*` available (and name the diff reference), or the operator waives the rendered S audit in writing.
- Why not REWORK: nothing in F's work was found wrong, and F cannot supply a missing tool.
