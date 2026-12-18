# [Fleet: let an operator lift a machine's start gate early](https://github.com/Performant-Labs/gridops/issues/397)

## Problem

After 3 start failures in 15 minutes, a machine stops accepting new runners (`start_health::start_gate`). Today an operator has no way to lift that early. The gate clears only when:

- the third most recent failure is more than 15 minutes old, or
- a start succeeds, which can't happen while the machine gets no new runners.

So even after the operator fixes the cause, such as a full disk, a stopped Docker or a network problem, the machine sits idle until the window ends while jobs queue.

## Proposal

Add an operator action that lifts the gate now.

- **API:** `POST /api/v1/fleet/hosts/{host_id}/start-gate/lift`, with the `fleet:operate` scope like the other machine actions. It records a `start_gate_lifted` fleet event with who lifted it and when, and returns the machine's new read. If the machine has no gate, it changes nothing and says so.
- **Rule:** `start_gate` treats the latest lift like a successful start. Only failures after it count, so the gate lifts at once. If the cause isn't fixed, three new failures set the machine aside again, so the protection stays.
- **UI:** an operator sees a "Start accepting runners now" button on the machine page and in the machine list, next to the "Not accepting new runners" message. A confirmation states the failure count and the time the gate would otherwise lift. The machine's events list shows the lift.
- **Audit:** the lift goes in the audit log like the other machine actions.
- **Everything that reads the gate agrees:** the Overview alert, the fleet health `start-gate:<host>` warning, release pre-flight's `start-gate` check and admission all use `start_gate`, so they need no separate rule. The host read, the Overview alert, admission and pre-flight see the lift at once. The fleet health warning clears when health is next computed: its answer is cached for up to 30 s (`CACHE_TTL_MILLIS`), as after any other machine action. Tests check each one.

## Tests

- `evaluate`: a lift after the failures clears the gate, and three failures after the lift set it again.
- HTTP: the lift needs `fleet:operate`, a user with read access only gets 403, it records the event and audit entry, a machine with no gate is left unchanged, and the host read and Overview alert clear at once, and the health warning is gone on the next computation (fresh cache, or the health clock advanced past the 30 s cache).
- UI: the button shows only to operators and only while the gate is set, and the confirmation shows the failures and the gate's end time.



## Implementation notes (from the architecture review, 2026-12-17)

- **Health cache:** option (a), chosen by the operator on 2026-12-18. No new hook from the lift into the health cache.
- **Event:** store it through `audit_and_event` as `fleet.host.start_gate_lifted` (target `host`), with the constant in `start_health.rs`. On the wire, the events read shows it as `start_gate_lifted` (`HostEventKindV1::StartGateLifted`).
- **Rule:** the lift is a reset like the latest successful start: only failures after max(latest success, latest lift) count, read inside `start_gate`, so every reader gets it.
- **Response:** `200 {"status": "lifted" | "not_gated", "item": <HostReadV1>}`. No body, no `expectedRevision`, no Idempotency-Key, and no `fleet_hosts.revision` bump.
- **UI:** move `useFleetAction` unchanged into `src/features/fleet/` and build one shared lift component that both the machine page and the list render. Show it on the existing rule (`projection === "host"` and a start gate set).
- **Also update:** the route in `router()` and `TOKEN_SCOPED_ROUTES`, both tables in `docs/fleet-api.md`, the OpenAPI path and `HostEventKind` enum, the docs that list how the gate clears, `startGateLabel`, `hostEventReadV1Schema` and `eventLabel`. Either mirror the lift in `scripts/fleet-health-oracle.py` or list it there as a simplification.


## Comments from the issue thread

Left out of the committed brief: the thread holds only run logistics (launches, stops, the first run's arch BLOCK, whose findings are folded into the Implementation notes above). Read them on #397.

## Source material read

- docs/fleet-api.md
- scripts/fleet-health-oracle.py
- crates/gridops-core/src/fleet/start_health.rs
- src/features/fleet/
- src/features/fleet/placement-failures.ts
- src/routes/_app/fleet.machines.$hostId.tsx
- src/routes/_app/fleet.index.tsx
- crates/gridops-api/src/fleet/health_live.rs
- crates/gridops-api/src/fleet/health.rs
- crates/gridops-core/src/fleet/registry/mod.rs
- crates/gridops-core/src/fleet/registry/queries.rs
- crates/gridops-api/src/fleet/enrollment.rs
- docs/fleet-agent.md
- docs/fleet-automation.md
- docs/handoffs/397/handoff-A.md (not found)
- docs/handoffs/397/wireframe.html (not found)
- docs/handoffs/397/decisions.md (not found)
- .claude/worktrees/0362-io-pressure (not found)
