# Handoff-A-dup: Phase 7 - Retry the registration-material fetch (anti-duplication gate, round 2)

**Date:** 2026-12-11
**Branch:** fix/339-bootstrap-retry
**Diff base:** 3d7cca4   **Diff head:** HEAD (e639c15)
**Reuse map:** brief.md "Where" (no separate survey map; the brief names the objects to extend)
**Verdict:** PASS

## Summary
F extended the objects the brief named and built no parallel path. The fetch is extended in place in the supervisor's command loop. The classification is extended in `start_health.rs` beside `is_start_failure`. The client change is a parameterized `exchange` behind the existing `send`. This round re-checks the rework since the round-1 PASS (42c1952): S's one finding was test-only, and T deleted `the_gates_other_inputs_still_count_as_recorded_today` and the helper, import and doc text only it used, in `crates/gridops-core/tests/fleet_start_gate_cause.rs`. No file under `crates/*/src` changed after 42c1952, so no architecture changed and no drift came in with the rework.

## Findings
| # | Severity | File:line | Finding | Suggested fix |
|---|---|---|---|---|
| 1 | warn | `crates/gridops-host-agent/src/supervisor.rs` (`Supervisor::registration`) | A second back-off loop sits beside `resend_while_leased` and `backoff`. The brief asks for a fixed 1/2/4/4 s schedule bounded by the command deadline. The existing helper uses full jitter, a 30 s cap and a lease deadline. Reusing it would mean parameterizing shared session code for one caller. This is a justified, documented divergence, not drift. | None needed. A follow-up could unify the two if a third caller appears. |
| 2 | warn | `crates/gridops-core/src/fleet/start_health.rs` (`CONTROL_PLANE`, `is_retryable_start_failure`) | The "not counted but retried" classification is a separate constant and predicate. The brief asks for exactly this decoupling. Callers are consistent: the gate, `fleet_health::hour` and `health_live` use `is_start_failure`; only `retry.rs` uses the retryable predicate. | None. |
| 3 | warn | `crates/gridops-host-agent/src/client.rs` (`ClientError::Rejected`) | A new error variant that only `bootstrap` produces. Other routes keep `Unavailable`. The `exchange` helper is shared, so there is no duplicate HTTP path. | None. |

Layering and dependency direction are unchanged: core owns the protocol code and the classification, and the agent only reports. `Registration` replaces `Option<Bootstrap>` at the single call site. Naming matches neighbours. The rework removed a test that duplicated the existing unit test `only_failures_the_machine_could_have_caused_count`, which lowers duplication. The surviving tests still use the `Value` and `json` imports, so no dead import was left behind. No drive-by edits of unrelated code.

No duplication; extension is clean.

## Notes for F
None.
