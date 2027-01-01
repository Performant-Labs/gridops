# Handoff-S: Phase 8 - The Tart agent is installed as a background process (#483, points 1 and 4)

**Date:** 2027-01-01
**Branch:** issue-0483-agent-process-type
**Issue:** #483
**Head reviewed:** `ccb50c9f`
**Handoff-T reviewed:** `docs/handoffs/0483-agent-process-type/handoff-T-green.md` (and `handoff-T-red.md`)
**Handoff-A reviewed:** `docs/handoffs/0483-agent-process-type/handoff-A.md` (and `handoff-A-dup.md`)
**Handoff-F reviewed:** `docs/handoffs/0483-agent-process-type/handoff-F.md`
**Operator-facing report:** none. Non-visual audit: the story has no UI surface and no UI file changed.

## Preconditions

- **A:** PASS on the plan and on the anti-duplication gate.
- **T:** PASS, no blocking issue.
- **Browser and visual diff:** not applicable.

## Spec and preview sanity check

The issue and the brief contradict no convention I checked. No hold.

## Spec compliance

Read from the issue, the brief, the diff against `master` and the code around it. I did not re-run T's tests.

| Requirement | Compliant | What was checked |
|---|---|---|
| The Tart template no longer uses `Background` | YES | `deploy/launchd/dev.gridops.tart-agent.plist` says `Standard`, the value the issue proved. |
| The host agent template is checked and decided, with the reason written down | YES | `Interactive`, as `scripts/install.sh` has it. The reason is in `docs/fleet-agent.md` and `decisions.md`. |
| A new installation does not run the Tart agent as a background process, and a test shows it | YES | The installer writes the plist from the template; `scripts/test-install-tart-agent.sh` checks `Standard`. |
| An existing installation can be changed | YES (read, not run) | `ProcessType` is not in the installer's kept `settings`, so a re-run replaces `Background`; a test covers this. `docs/macos-runners.md`, `docs/fleet-agent.md` and the CHANGELOG give the steps and how to see the value. |
| The steps are ones a person can follow | YES (read, not run) | `bootout` then `bootstrap`, not `kickstart -k`; an idle machine is asked for. `plutil -extract ... raw` without `-o` prints to standard output and does not write over the file: checked in the public Swift source of `plutil` (`swift-corelibs-foundation`), not with Apple's shipped tool. |
| A slow agent gives an event that names the missing answer and the limit, not capacity | YES | Admission: `timeLimitSeconds` from the manager, then `manager_failure`, then `wait_message`. Runner list: `providerErrors.tart`, then `unavailable_reason`. A full host keeps the capacity sentence. |
| The reason travels the existing way, no second channel | YES | One optional field in the existing `503` body and partial list; the existing reason string and event metadata. |
| The tests for a sleeping Mac still pass, unchanged in what they check | YES | Only additions in both `tart_outage_tests.rs`; T reports them passing. |
| `TART_AGENT_READ_TIMEOUT` and the waiting rule unchanged; points 2 and 3 not built | YES | The diff changes neither; `pool_wait` only shares its prefix step. |
| No file of #505 touched | YES | Diff file list. |
| Documents agree with the code | YES | A VM start, removal and log read pass no read limit, so the statement that they carry no `timeLimitSeconds` holds, and the fixed text for a failed start is still right. |

## Quality audit

| Area | Result | Notes |
|---|---|---|
| API consistency | PASS | Status, code, `error` text and `kind` unchanged; the new field is optional and safe across mixed versions. |
| Error handling | PASS | Timed out, stalled mid-answer, refused, no own limit, and odd field values are all handled. |
| UI/UX match to spec | N/A | No UI change. See advisory 1. |
| Accessibility | N/A | |
| Architecture gate | PASS | A's two verdicts are PASS; nothing here conflicts with them. |
| Code organization | PASS | Small and local; no dead code or TODO; no new dependency. |
| Security | PASS | Only a whole number is taken from the manager, so no agent address can reach a served text. Added text holds no name, and the one address is from the documentation range. |
| Performance | PASS | No new call or query. |
| Visual regression | N/A | |
| Naming consistency | PASS | `timeLimitSeconds` follows the camelCase of the body; `ProviderError` renames to match. |
| Test quality (`<release>/testing/test-quality.md` §7) | PASS | See below. |

### Test quality

- **Manager, 2 tests:** one pins which refusals carry the limit (silent, stalled, refused, connect timeout of a start), one the same for the partial list. They cover the two places the manager writes the field.
- **Reconciler, 4 tests:** the case in the issue (with a full Docker host as the negative), the fallback without a limit, the whole-number rule, and the host-first wait on the list. Each guards its own branch. The limit of 7 seconds means a hard-coded 5 fails.
- **Shell, 3 checks:** new install, re-run over `Background`, host agent template against the installer. Each fails on the old value or on an installer that keeps it.
- **Proportion:** suited to a two-point story. Nothing to delete or merge. T showed each new test red before the code.

## Scope check

F delivered points 1 and 4, no more. `scripts/install-tart-agent.sh` and `docs/fleet-automation.md` rightly needed no change.

## Verdict

PASS. The brief's scope is met and spec-compliant, and the quality is acceptable. Ready for O to commit.

For the report and the pull request (`Refs #483`):

- **Not built:** point 2 (a cheaper slot check) and point 3 (a longer answer time).
- **Not proven, needs a real Mac:** that `Standard` makes the health check quick; that launchd applies the changed value after the documented restart; that `ps` shows other users' `tart run` processes. None of the documented `plutil` or `launchctl` steps was run.

## Advisory notes

1. **The pool page still blames capacity.** `src/features/runner-pools/waiting-notice.ts` titles this wait "Waiting for host capacity" and adds "The runner host is at its safe limit" right after the new reason. Point 4 of the issue asks for the event text, so this does not block, but a reader of the page is still sent to look for a full machine. Worth a follow-up issue.
2. The API still adds the Docker host's `capacitySnapshot` to the "Runner provisioning waiting" event.
3. The brief asks that a made-up token in a test start with `test-`, `dummy-` or `example-`. The added line `crates/gridops-manager/src/tart_outage_tests.rs:865` copies the file's existing `tart-agent-token` (lines 158 and 742) instead. It is not a credential.
4. A's two warnings on the manager's error handling stand; neither needs follow-up now.
5. Two timing tests outside this change each failed once under load (F and T). CI's full run is the check to watch.
