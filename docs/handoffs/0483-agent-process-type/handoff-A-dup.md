# Handoff-A-dup: Phase 7 - The Tart agent is installed as a background process (#483, points 1 and 4)  (anti-duplication gate)

**Date:** 2027-01-01
**Branch:** issue-0483-agent-process-type
**Diff base:** 6c1c2f78   **Diff head:** 596d2bfe
**Reuse map:** none in the run directory; the brief and `handoff-A.md` name the objects to extend
**Verdict:** PASS

## Summary

F extended the named objects and built no parallel path. The time limit travels as one optional field in the manager's existing `503 tart_agent_unavailable` and in `providerErrors`, and reaches the event through `manager_failure`, `ManagerView::unavailable_reason` and `tell_pool_waits`. There is no new module, error code, event name or channel, and the contract is the one settled in the up-front review.

What was checked:

- **Manager:** `tart_agent_unavailable` takes the call's `limit`, and both callers pass it. The new variant `TartAgentTimedOut` answers with the same status, code and message as before. The up-front review allowed either a variant or an optional field. The existing `TimedOut` variant answers `408` with another code, so it could not be reused.
- **Manager, other readers of the error:** `provider_error` is the only place in the crate that matches on the `tart_agent_unavailable` code, and it handles the new variant.
- **Reconciler:** one helper, `missed_time_limit`, serves both the admission and the runner list. The prefix stripping of `pool_wait` was moved into `reason_message` and is shared, not copied. `wait_message` replaces the one literal at the only place that writes "Runner provisioning waiting", and picks by code substring as `deferred_manager_error` and `host_capacity_exhausted` do.
- **Outage handling:** nothing compares the text of a pool's reason, so the new wording does not affect how an outage begins or ends.
- **Templates and installer:** the two plist values are those of the up-front review. The installer is unchanged, and `ProcessType` was not added to its kept settings.
- **Tests:** they extend the existing outage tests, the stand-in manager and the two installer tests.

## Findings

| # | Severity | File:line | Finding | Suggested fix |
|---|---|---|---|---|
| 1 | warn | `crates/gridops-manager/src/main.rs:1653` | `provider_error` returns early for the new variant and writes `unreachable` and the fixed message a second time, beside the match arm for the same case. | Optional: let both cases go through the one `(kind, message)` match and add `timeLimitSeconds` to the result. |
| 2 | warn | `crates/gridops-manager/src/main.rs:308` | "Agent unavailable" now has two forms, `Upstream` with the code and `TartAgentTimedOut`. A later match on the code alone would miss the second. Today none does. | No change needed now. Keep it in mind when a new reader of this error is added. |

Neither needs follow-up work. There was no rework, so no drift was introduced after GREEN.

Still not built, as the up-front review noted (its finding 7): the pool page says "Waiting for host capacity" beside the new reason, and the API adds the Docker host's capacity to this event. It belongs in the report.

## Notes for F

None needed for a PASS.
