
## Phase 2 - Design (D)

- **Decided:** Low-fi HTML wireframe (`wireframe.html`) with 6 screens plus a copy table: gated machine page, confirmation, outcome toasts, post-lift and events states, no-button cases, machine list. The button sits inside the existing "Not accepting new runners" callout on the page and in the status badge group on the list, via one shared component.
- **Assumed:** The toast, event label ("Start gate lifted") and confirmation copy are proposals; the button text is the brief's. The lift is not styled as destructive because three new failures re-set the gate.
- **Hedged:** A read-grant-only user sees the button and gets 403 (brief accepted this). The events row shows no actor.
- **Evidence:** Brief `docs/handoffs/397-brief.md`; `src/routes/_app/fleet.machines.$hostId.tsx` (HostAlerts, EventsSection, useFleetAction), `src/routes/_app/fleet.index.tsx` (MachineRow), `src/components/confirm-dialog.tsx`, `src/features/fleet/placement-failures.ts`. Rendered in headless Chrome and viewed.

## Phase 3 - Architecture plan review (A) — 2026-12-18 14:18 MST (Baja)
- **Decided:** PASS, with no block findings. The amended brief resolves run 1's block by choosing option (a): the health warning clears on the next health computation (30 s cache), with no hook from the lift into the health cache. The rule goes in `start_health::start_gate`. The host read, `host_live_reads` (so the health concern), the Overview alert, admission and pre-flight (through the host read) all call it; the hourly failure counts are statistics, not gate readers. The action follows `set_host_lifecycle` (`ensure_system_admin` + `audit_and_event`, `fleet:operate`).
- **Assumed:** "Move `useFleetAction` unchanged" means a pure move with no behavior change for existing callers. If the design gate keeps D's separate `not_gated` info toast, the one allowed change is a backward-compatible extension of `run` so the toast can depend on the result, never a copy of the hook in the lift component.
- **Hedged (warnings for T and F):**
  - OpenAPI has no `HostEventKind` enum: add the kind to the events 200 description instead, as with `placement_retried`.
  - `docs/fleet-api.md` "Idempotency and retries" needs a row (idempotent by state), beside the two tables the brief names.
  - Reuse the one `QueryError` mapping (`query::query_error`), don't copy it.
  - The Python oracle already ignores successful starts, so list lifts as a simplification rather than mirroring them.
- **Evidence:** Read `start_health.rs`, `registry/{mod,queries,retire,delete}.rs`, `fleet/{mod,enrollment,query,error,health,health_live}.rs`, `state.rs`, `resources.rs` (`start_gate_alerts`), `admission.rs`, `fleet_health/hour.rs`, `access.rs`, `scripts/{fleet-health-oracle.py,release-preflight.sh}`, `docs/openapi/gridops-v1.json`, `docs/fleet-api.md`, both fleet routes, `src/features/fleet/{admin-api,admin-contracts,query-contracts,placement-failures,machine-budget-section}`, handoff-D and the wireframe. Grepped every `start_gate` caller and every use of the gate constants.
