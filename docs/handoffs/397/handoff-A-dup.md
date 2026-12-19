# Handoff-A-dup: Phase 7 - Lift a machine's start gate early (#397)  (anti-duplication gate)

**Date:** 2026-12-18
**Branch:** issue-397-start-gate-lift
**Diff base:** e45d76a   **Diff head:** 6c4d747
**Reuse map:** docs/handoffs/397/handoff-A.md ("Reuse map (baseline for Phase 7)")
**Verdict:** PASS

## Summary
F extended the analogous objects the map named and built no parallel path. The gate rule lives only in `start_health::start_gate`. Every item on A's "Must not exist" list is absent, and the new objects are the ones the map justified.

## Findings
| # | Severity | File:line | Finding | Suggested fix |
|---|---|---|---|---|
| 1 | info | `crates/gridops-core/src/fleet/start_health.rs` (`start_gate`) | One `MAX(created_at)` read of the latest lift, combined with `last_success` through `Option::max`, then the unchanged pure `evaluate`. No second gate rule in any reader (host read, Overview alert, admission, pre-flight and health all reuse `start_gate`). | none |
| 2 | info | `crates/gridops-core/src/fleet/registry/start_gate.rs` | The one new `RegistryService` method follows `set_host_lifecycle` (`require_user`, `ensure_system_admin`, `audit_and_event`). The submodule placement matches the `retire.rs`/`delete.rs` precedent. No separate audit or event write. | none |
| 3 | info | `crates/gridops-api/src/fleet/enrollment.rs`, `query.rs` | One handler, one status-tagged response enum shaped like `IssueResponse`/`RecoveryResponse`. `query_error` is widened to `pub(super)` rather than copied (A finding 4). | none |
| 4 | info | `src/features/fleet/use-fleet-action.ts`, `start-gate-lift.tsx` | `useFleetAction` is moved (not copied) and extended once, backward compatibly (A finding 1). No hand-rolled try/catch/toast/invalidate and no second hook. One `StartGateLift` component is rendered by both routes, and `fleet.index.tsx` has no copy. `grep` finds one `function useFleetAction`. | none |
| 5 | info | `docs/openapi/gridops-v1.json`, `scripts/fleet-health-oracle.py` | No new `HostEventKind` enum (A finding 2). The oracle is docstring-only (A finding 5). The `HostEventKindV1` and zod/`eventLabel` additions extend the existing enums. | none |

No health-cache hook, no revision bump, no body, `expectedRevision` or Idempotency-Key, and no schema migration were added. No drift introduced during rework. No duplication; extension is clean.

## Notes for F
None.
