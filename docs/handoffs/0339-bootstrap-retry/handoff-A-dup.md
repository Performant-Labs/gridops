# Handoff-A-dup: Phase 7 - Retry the registration-material fetch (anti-duplication gate)

**Date:** 2026-12-11
**Branch:** fix/339-bootstrap-retry
**Diff base:** 3d7cca4   **Diff head:** HEAD (42c1952)
**Reuse map:** brief.md "Where" (no separate survey map; the brief names the objects to extend)
**Verdict:** PASS

## Summary
F extended the objects the brief named and built no parallel path. The fetch is extended in place in the supervisor's command loop. The classification is extended in `start_health.rs` next to `is_start_failure`. The client change is a parameterized `exchange` behind the existing `send`. The one new object, the supervisor's fixed-schedule back-off loop, is justified in handoff-F.

## Findings
| # | Severity | File:line | Finding | Suggested fix |
|---|---|---|---|---|
| 1 | warn | `crates/gridops-host-agent/src/supervisor.rs` (`Supervisor::registration`) | A second back-off loop sits beside `resend_while_leased` and `backoff`. The brief asks for a fixed 1/2/4/4 s schedule bounded by the command deadline. The existing helper uses full jitter, a 30 s cap and a lease deadline. Reusing it would mean parameterizing shared session code for one caller. This is a justified small divergence, not drift. | None needed. A follow-up could unify the two if a third caller appears. |
| 2 | warn | `crates/gridops-core/src/fleet/start_health.rs` (`CONTROL_PLANE`, `is_retryable_start_failure`) | The "not counted but retried" classification is a separate constant and predicate. The alternative, a fourth entry in `NOT_THE_MACHINES_FAULT`, would make it unretried (the brief's decoupling). Callers are consistent: gate, `fleet_health::hour` and `health_live` use `is_start_failure`; only `retry.rs` uses the retryable predicate. | None. |
| 3 | warn | `crates/gridops-host-agent/src/client.rs` (`ClientError::Rejected`) | A new error variant that only `bootstrap` produces. Other routes keep `Unavailable`. This is a deliberate narrow extension (F's rationale in handoff-F). The `exchange` helper is shared, so there is no duplicate HTTP path. | None. |

Layering and dependency direction are unchanged: core owns the protocol code and the classification, and the agent only reports. `Registration` replaces `Option<Bootstrap>` at the single call site. No schema or dependency change. Naming matches neighbours (`FailureCode::ControlPlane` with wire `control_plane`; `is_retryable_start_failure`). No drive-by edits of unrelated code (the `placement.rs` and `recovery.rs` test touches are one line each).

No duplication; extension is clean.

## Notes for F
None.
