# Handoff-A: Phase 3 - Lift a machine's start gate early (#397)  (up-front plan review)

**Date:** 2026-12-18
**Branch:** issue-397-start-gate-lift
**Brief reviewed:** docs/handoffs/397-brief.md   **Reuse map:** none as a separate file (no `survey.md` this run); the brief's "Implementation notes" carry it, and the map below restates it for Phase 7   **Wireframe:** docs/handoffs/397/wireframe.html (approval line in handoff-D still blank)
**Verdict:** PASS

## Summary

PASS. The amended brief resolves the one block from run 1's review (2026-12-17). It picks option (a): the fleet health warning clears on the next health computation, within the 30 s `CACHE_TTL_MILLIS`, and there is no new hook from the lift into the health cache. The rest of the plan matches the codebase:
- The rule goes inside `start_health::start_gate`, which every Rust reader calls.
- The action follows the `set_host_lifecycle` seam (`ensure_system_admin` + `audit_and_event`, handler in `fleet/enrollment.rs`, `fleet:operate`).
- The UI reuse is one shared component in `src/features/fleet/`.

Four warnings below are binding pointers for T and F. Each one closes a gap where the brief's wording points at something missing or would lead to a copy.

## Findings

| # | Severity | Plan element | Drift dimension | Finding | Suggested fix |
|---|---|---|---|---|---|
| 1 | warn | "move `useFleetAction` unchanged into `src/features/fleet/`" + wireframe screen 3 (a neutral info toast for `not_gated`) | pattern consistency / anti-duplication | `run(id, action, success: string)` always shows `toast.success(success)` and drops the action's result (`src/routes/_app/fleet.machines.$hostId.tsx:121-136`). The one caller with a status-tagged response, recover (`:438-441`), reads `result.status` inside the action and keeps one fixed success toast. As written, "unchanged" and D's separate `not_gated` info toast can't both hold. The easy ways out are a second try/catch/toast/`invalidateQueries(["fleet"])` block in the lift component (a copy of `useFleetAction`), or two toasts for one click. | Read "unchanged" as: the move itself is a pure move, with the same behavior for its seven existing callers. To keep D's `not_gated` info toast, extend `run` once in its new home, compatible with existing callers: they keep passing a string, and a new optional form lets the toast's message and tone depend on the action's result. Give it its own unit test. If the design gate drops the separate toast, call `run` as recover does, with one success message for both outcomes. **Must not exist:** a hand-rolled try/catch/toast/invalidate in the lift component, a second copy of the hook, or two toasts per click. |
| 2 | warn | "Also update: … the OpenAPI path and `HostEventKind` enum" | contract consistency / abstraction level | `docs/openapi/gridops-v1.json` has no `HostEventKind` schema. The events read's 200 response is `{"type":"object"}`, and its description names the kinds (`:774`); that is how `placement_retried` was added. Adding a new enum component for this one story would put the spec at a different level of detail than its neighbors. | Add one sentence to the events 200 description naming `start_gate_lifted`. Model the new path entry on `/lifecycle` (`:2908`): tag `fleet-operate`, security bearer `fleet:operate` + cookie, `HostId` parameter, **no** requestBody, 200 `{"type":"object"}` described as `{status: "lifted"\|"not_gated", item}`, default `ErrorResponse`. Update the `StartGate` description (`:214`, "or sooner if a start on it succeeds"). The enforced kind lists are `HostEventKindV1` (Rust) and `hostEventReadV1Schema` (zod). |
| 3 | warn | "both tables in `docs/fleet-api.md`" | completeness (docs) | A third table, "Idempotency and retries" (`docs/fleet-api.md:586-608`), says any mutating browser route **not** listed takes `expectedRevision`. The lift takes none, so leaving it out makes the doc say the wrong thing. The gate paragraph (`:776-789`, "A start that succeeds on the machine lifts it at once") also lists the gate's ways out. | Add a row: `POST /fleet/hosts/{id}/start-gate/lift` \| idempotent by state \| `200` with `status: "not_gated"` (like the two `revoke` rows). Add the lift to the `:776-789` paragraph. The "Routes" and "Who may call what" rows follow `/lifecycle` (`browser, fleet:operate`; `required \| fleet:operate \| exact \| accepted`). `crates/gridops-api/src/access.rs:281` and `:299` check the second table against `router()` and `TOKEN_SCOPED_ROUTES`. |
| 4 | warn | "The handler then calls `get_host` and returns `{status, item}`" (brief's Response note) | pattern consistency (error mapping) | No write handler calls a query method today. The `QueryError` → `FleetApiError` mapping exists only as the private `query_error` in `crates/gridops-api/src/fleet/query.rs:122`, while `registry_error` sits on `RequestContext` (`crates/gridops-api/src/fleet/error.rs:51`). A lift handler in `enrollment.rs` that copies that match to map `get_host`'s error would be a second copy. | Keep one mapping. Either make `query::query_error` `pub(super)`, or move it beside `registry_error` as `RequestContext::query_error`, a planned move that changes no behavior. Add no new error codes. Build the response as a `status`-tagged enum (`tag = "status"`, `rename_all = "snake_case"`, `rename_all_fields = "camelCase"`) like `IssueResponse`/`RecoveryResponse` (`enrollment.rs:95-111`, `:177-192`), carrying the `HostReadV1` from `QueryResult.item`. |
| 5 | warn | "Either mirror the lift in `scripts/fleet-health-oracle.py` or list it there as a simplification" | completeness (parallel implementation) | The oracle's `start_gate` (`scripts/fleet-health-oracle.py:1221`) already ignores successful starts, even though its docstring says "since the last successful start". Mirroring only the lift would make it model lifts but not successes, which is not the reset rule the brief defines. | Take the simplification route: list "lifts (like successful starts) are not modelled" under the oracle's "Simplifications" docstring, and keep lifts out of the end-to-end seed (`crates/gridops-api/src/fleet/health_e2e_tests.rs`). |

Run 1's block (health cache) is resolved. Under option (a) no write touches `FleetHealthState`. The HTTP test reads health on a fresh `AppState`, or advances the health clock with `AppState::with_fleet_health_clock` (`crates/gridops-api/src/state.rs:186`) past 30 s before the second read.

## Notes for O

None are required for PASS. Finding 1 depends on the design gate: handoff-D's approval line is still blank. If the operator keeps D's separate `not_gated` info toast, the allowed change to `useFleetAction` is the backward-compatible extension in finding 1, not a copy.

## Reuse map (baseline for Phase 7)

- **Closest analogous feature:** setting a machine's lifecycle. `RegistryService::set_host_lifecycle` (`crates/gridops-core/src/fleet/registry/mod.rs:886`) → handler `lifecycle` (`crates/gridops-api/src/fleet/enrollment.rs:353`, `FleetWriteUser<Operate>`) → `setHostLifecycle` (`src/features/fleet/admin-api.ts:40`) → `LifecycleSection` with `useFleetAction` + `confirmAction`.
- **Extend, don't add new:**
  - `start_health::start_gate`, and `evaluate` inside it. The lift is a reset, like the latest successful start: floor = max(latest success, latest lift) + 1.
  - Read the latest lift with one `MAX(created_at)` on `fleet_events_host_kind_time_idx`, bounded `created_at >= since`, after the `failures.len() < START_GATE_FAILURES` early return, as `last_success` is read. `evaluate` stays pure.
  - Define `START_GATE_LIFTED_EVENT = "fleet.host.start_gate_lifted"` in `start_health.rs`. The registry already depends on `start_health` (`queries.rs:1967`); `start_health` must never import the registry.
  - Readers confirmed to go through `start_gate`:
    - the host read (`start_gate_read`, `queries.rs:1962`, used by `get_host`/`list_hosts`);
    - `host_live_reads` (`queries.rs:2550`), so the `start-gate:<host>` health concern (`health_live.rs:313`);
    - the Overview alert (`resources.rs:6076`);
    - admission and `machines_failing_starts` (`admission.rs:874`, `:331`);
    - release pre-flight, through the host read's `startGate` (`scripts/release-preflight.sh:297`).
  - `fleet_health/hour.rs:375`, `health_live.rs:704` and the reconciler's host rollup only count failures for statistics. They are not gate readers and need no change.
- **New objects that are justified (none has an existing counterpart):**
  - one `RegistryService` method: `ensure_system_admin`, host exists and not deleted, `start_gate(&mut tx, …)`, then `audit_and_event` (target `host`) or commit nothing and return not-gated. It goes in `registry/mod.rs` next to `set_host_lifecycle`, or in a `registry/start_gate.rs` submodule as `retire.rs`/`delete.rs` do.
  - one handler, plus its route in `router()` and `TOKEN_SCOPED_ROUTES` (`crates/gridops-api/src/fleet/mod.rs`);
  - `HostEventKindV1::StartGateLifted` with an exact match in `event_kind()` (`queries.rs:1854`);
  - one client function in `admin-api.ts`, with its zod schema in `admin-contracts.ts` reusing `hostReadV1Schema`;
  - one shared lift component in `src/features/fleet/`, with text helpers next to `startGateLabel` in `placement-failures.ts`;
  - the new kind in `hostEventReadV1Schema` and `eventLabel`.
- **Planned refactor-to-extend (approved):** move `useFleetAction` into `src/features/fleet/` (precedent `src/features/agent/use-agent-run.ts`) and import it in both routes. The only allowed change is finding 1's.
- **Must not exist:**
  - a second gate rule in any reader;
  - an event plus audit write that bypasses `audit_and_event`;
  - a hook from the lift into the health cache;
  - a copy of `useFleetAction`, or of the lift button, confirmation or toasts, in `fleet.index.tsx`;
  - a second `QueryError` mapping;
  - a new OpenAPI `HostEventKind` enum;
  - a `fleet_hosts.revision` bump, a request body, `expectedRevision` or an Idempotency-Key on the lift.

## Patterns referenced

- `crates/gridops-core/src/fleet/start_health.rs`: the gate rule (`evaluate`, `start_gate`), the single source for every reader.
- `crates/gridops-core/src/fleet/registry/mod.rs` and `registry/queries.rs`: `set_host_lifecycle`, `audit_and_event`, `ensure_system_admin`, `event_kind`, `start_gate_read`, `host_live_reads`, `get_host`.
- `crates/gridops-api/src/fleet/enrollment.rs`, `fleet/mod.rs`, `fleet/query.rs`, `fleet/error.rs`: machine-action handlers, status-tagged responses, route and scope tables, error mapping.
- `crates/gridops-api/src/fleet/health.rs`, `health_live.rs`, `state.rs`: the 30 s per-window cache, the live `start-gate:<host>` concern, the test clock.
- `src/routes/_app/fleet.machines.$hostId.tsx`, `src/routes/_app/fleet.index.tsx`, `src/features/fleet/{admin-api.ts,admin-contracts.ts,query-contracts.ts,placement-failures.ts,machine-budget-section.tsx}`, `docs/openapi/gridops-v1.json`, `docs/fleet-api.md`: UI action, confirmation and shared-module patterns, plus the contract docs.
