# Handoff-F: Phase 5 - Lift a machine's start gate early (#397)

**Date:** 2026-12-18
**Branch:** issue-397-start-gate-lift
**Issue:** #397

## What was done
- `crates/gridops-core/src/fleet/start_health.rs`: new `START_GATE_LIFTED_EVENT = "fleet.host.start_gate_lifted"`. `start_gate` now reads the latest lift (`MAX(created_at)` on `fleet_events`, `created_at >= since`, after the early return for fewer than 3 failures, the same way `last_success` is read) and passes `max(last_success, last_lift)` to `evaluate`. `evaluate` is unchanged and still pure. Doc comments updated.
- `crates/gridops-core/src/fleet/registry/start_gate.rs` (new): `RegistryService::lift_start_gate(principal, host_id) -> StartGateLift { Lifted, NotGated }`. In one `BEGIN IMMEDIATE` transaction it runs `require_user`, `ensure_system_admin`, checks the host exists and isn't deleted (404 otherwise), then `start_gate(&mut tx, …)`. No gate: it commits nothing and returns `NotGated`. Gate set: one `audit_and_event` (target `host`, metadata = the gate it lifted) and returns `Lifted`.
- `crates/gridops-core/src/fleet/registry/mod.rs`: registers `mod start_gate` and re-exports `StartGateLift`.
- `crates/gridops-core/src/fleet/protocol/query.rs`: `HostEventKindV1::StartGateLifted`.
- `crates/gridops-core/src/fleet/registry/queries.rs`: `event_kind()` matches `START_GATE_LIFTED_EVENT` exactly and maps it to `StartGateLifted`.
- `crates/gridops-api/src/fleet/enrollment.rs`: handler `lift_start_gate` (`FleetWriteUser<Operate>`, `FleetPath<HostId>`, no body). It calls the registry, then `get_host`, and returns the status-tagged `StartGateLiftResponse { Lifted { item }, NotGated { item } }` (`tag = "status"`, snake_case), shaped like `IssueResponse` and `RecoveryResponse`.
- `crates/gridops-api/src/fleet/query.rs`: `query_error` is now `pub(super)`, so the lift reuses the one `QueryError` mapping (A finding 4).
- `crates/gridops-api/src/fleet/mod.rs`: adds the route `POST /api/v1/fleet/hosts/{host_id}/start-gate/lift` in `router()` and in `TOKEN_SCOPED_ROUTES` (`fleet:operate`).
- `src/features/fleet/use-fleet-action.ts` (new): `useFleetAction` moved out of the machine page. The only change is A finding 1's backward-compatible extension: `run`'s third argument is still a string (all existing callers), or it can be a function of the action's result that returns `{message, tone: "success" | "info"}`. A click still shows exactly one toast.
- `src/features/fleet/start-gate-lift.tsx` (new): `StartGateLift({ host, size?, variant?, className? })`, the one shared button, confirmation and toast component. It renders only when `projection === "host"` and `startGate` is set. The button reads "Starting…" and is disabled while the lift runs. It has `data-testid="start-gate-lift"`.
- `src/features/fleet/placement-failures.ts`: new `startGateLabel` tail per the wireframe, plus text helpers `startGateLiftLabel`, `startGateLiftConfirmation` and `startGateLiftNotice`.
- `src/features/fleet/admin-api.ts`: `liftStartGate(hostId)`, a bare POST (no body, no key).
- `src/features/fleet/admin-contracts.ts`: `startGateLiftResultSchema` (`status` enum plus `item: hostReadV1Schema`).
- `src/features/fleet/query-contracts.ts`: `start_gate_lifted` added to `hostEventReadV1Schema.kind`.
- `src/routes/_app/fleet.machines.$hostId.tsx`: the local `useFleetAction` is removed and the hook is imported. `StartGateLift` sits inside the "Not accepting new runners" callout, with the wireframe's hint line. `eventLabel.start_gate_lifted = "Start gate lifted"`.
- `src/routes/_app/fleet.index.tsx`: `<StartGateLift host={full} size="xs" variant="outline" />` in the status cell's badge group, after the badge and the phone-only message, outside the row link.
- `docs/fleet-api.md`: rows in the Routes table, "Who may call what" and "Idempotency and retries" (idempotent by state, `200 not_gated`), and the gate paragraph now lists the lift as a way out.
- `docs/openapi/gridops-v1.json`: new path entry modelled on `/lifecycle` with no requestBody. The `StartGate` description and the events 200 description name the lift. No new `HostEventKind` enum (A finding 2).
- `docs/fleet-agent.md`, `docs/fleet-automation.md`: the gate's ways out now include the lift.
- `scripts/fleet-health-oracle.py`: a docstring-only "Simplifications" entry saying the oracle models neither lifts nor successful starts, and the seed holds no lift (A finding 5).

## Design decisions
- **Where the rule goes:** only in `start_health::start_gate`. The lift is a second reset input next to `last_success`, combined with `Option::max`, so `evaluate`'s signature and tests stay as they are. The alternative, adding a third `evaluate` parameter, would mean a test change, and the effect is the same.
- **Registry submodule (`registry/start_gate.rs`) rather than adding to `mod.rs`:** A allowed either. `retire.rs` and `delete.rs` are the precedent, and `mod.rs` is already over 2,300 lines.
- **Host existence check before `start_gate`:** an unknown or deleted host is `404 not_found`, as the test expects. I don't require `approved`, unlike `set_host_lifecycle`: a machine that isn't approved has no placements and so no gate, and it answers `not_gated` instead of a 400.
- **Audit and event metadata:** `{failures, since, until}` of the gate that was lifted. It is useful in the audit log, and the rule never reads it.
- **Toast tone:** I extended `run` with a result-to-notice function instead of adding a second toast path (A finding 1). The tone switch is an explicit `if`, so the mock's `toast.info` and `toast.success` are both called through their named members.
- **The machine page's hint line** ("Use this after you have fixed the cause…") lives in the route, not in the component: the wireframe shows it only on the page, and the list stays quiet.

## Reuse / extend-vs-new
- Extended `start_health::start_gate` (the one gate rule), `HostEventKindV1` and `event_kind()`, `hostEventReadV1Schema`, `eventLabel`, `startGateLabel`, `query::query_error` (visibility only), and `useFleetAction`, moved under A's approved refactor and extended compatibly.
- New objects, each named as justified in A's Reuse map: one `RegistryService` method (in `registry/start_gate.rs`), one handler plus its route and scope rows, one client function plus its zod schema, one shared component (`StartGateLift`), and the text helpers next to `startGateLabel`.
- Nothing on A's "must not exist" list exists: there is no second gate rule, no event or audit write outside `audit_and_event`, no health-cache hook, no copy of `useFleetAction` or of the lift UI in `fleet.index.tsx`, no second `QueryError` mapping, no OpenAPI `HostEventKind` enum, and no revision bump, body, `expectedRevision` or Idempotency-Key.

## Architecture notes for A
- Layers: core rule (`start_health`), registry (new submodule, `audit_and_event` and `ensure_system_admin` reused), wire enum (`HostEventKindV1` gains a variant), API (one handler and route, `query_error` widened to `pub(super)`), frontend shared module (`use-fleet-action.ts` moved from the route, `start-gate-lift.tsx` new).
- Public interface changes: `RegistryService::lift_start_gate` and `registry::StartGateLift` (new), `start_health::START_GATE_LIFTED_EVENT` (new), `HostEventKindV1::StartGateLifted` (new wire value), and a new HTTP route. Dependency direction is unchanged: the registry imports `start_health`, and `start_health` never imports the registry.
- No schema migration. The latest-lift read uses the existing `fleet_events_host_kind_time_idx` (host_id, kind, created_at), the same index as the failure read.

## Deviations from spec / wireframe
None. The copy is the wireframe's section 7, word for word. The button's primary or outline variant and size follow the wireframe: primary `sm` on the page, outline `xs` in the list.

## Tier 1 self-check (incl. tests now GREEN)
Every command ran under the run's build env and process guard. The machine state was GREEN throughout.

T's new tests, now GREEN:
```
cargo test -p gridops-core --test fleet_start_gate_lift --test fleet_query_contracts
test shared_browser_query_responses_roundtrip_without_aliases_or_version_drift ... ok
test a_lift_after_the_failures_opens_the_gate_and_three_failures_after_it_close_it_again ... ok

cargo test -p gridops-api --bin gridops-api -- start_gate_lift_health_tests access:: openapi::
test fleet::start_gate_lift_health_tests::the_health_warning_is_gone_when_health_is_next_computed_after_a_lift ... ok
test access::tests::the_documented_matrix_lists_exactly_the_registered_routes ... ok
test access::tests::the_documented_scopes_are_the_token_scope_table ... ok
test fleet::openapi::tests::the_spec_matches_the_token_scope_table_in_both_directions ... ok
test result: ok. 13 passed; 0 failed

cargo test -p gridops-api --test fleet_http -- start_gate_lift:: lift_route_negative_matrix the_release_preflight_passes_the_start_gate_once every_route_in_the_documented_matrix_behaves_as_documented
test start_gate_lift::a_user_with_read_access_only_is_refused_and_the_gate_stays ... ok
test release_preflight::the_release_preflight_passes_the_start_gate_once_the_release_token_lifts_it ... ok
test start_gate_lift::an_operator_lifts_a_gated_machine_and_the_host_read_and_overview_see_it_at_once ... ok
test start_gate_lift::admission_places_the_waiting_runner_on_a_lifted_machine_at_once ... ok
test start_gate_lift::lifting_a_machine_with_no_gate_changes_nothing_and_says_so ... ok
test token_access::every_route_in_the_documented_matrix_behaves_as_documented ... ok
test token_access::lift_route_negative_matrix ... ok
test result: ok. 7 passed; 0 failed
```
Full regression:
```
cargo test -p gridops-core -p gridops-api   -> every "test result: ok", 0 failed
  (incl. 209 passed / 4 ignored; 188 passed / 1 ignored (fleet_http); 454 passed / 1 ignored; …)
npx vitest run   -> Test Files 76 passed (76); Tests 773 passed (773)
  (incl. tests/start-gate-lift.test.ts 6/6, placement-failures, fleet-query-contracts, fleet-query-api)
```
Static checks:
```
cargo fmt --all -- --check                     -> exit 0
cargo clippy -p gridops-core -p gridops-api --all-targets -- -D warnings -A clippy::unused_async_trait_impl
                                               -> Finished, no warnings
npx vite build                                 -> exit 0
npx tsc --noEmit                               -> exit 0
npm run lint (eslint src tests … --max-warnings=0) -> exit 0
npx redocly lint docs/openapi/gridops-v1.json  -> valid; 72 warnings (base 71: the one new is
                                                  operation-operationId, which all 67 existing operations
                                                  also lack)
```
The server starts: the `fleet_http` tests run the real `gridops-api` binary and get the expected status codes.

## Evidence appendix
docs/handoffs/397/evidence.md

## Tests that look wrong (for T)
None.

## Known issues
- Clippy needs `-A clippy::unused_async_trait_impl` (rustc 1.98.1). The errors it reports without that flag come from code written before this change, in files it doesn't touch (as T recorded at Phase 4). `enrollment.rs:46` is one of them, and this change doesn't affect that line.
- The design gate's approval line in handoff-D is still blank. If the operator changes the copy, the text lives in `placement-failures.ts` (helpers and `startGateLabel`) and the route's hint line.
- T's planned Phase 6 follow-up (a direct unit test of `useFleetAction`'s result form) is T's to write. The shape is `run<T>(id, action: () => Promise<T>, success: string | ((result: T) => {message, tone: "success" | "info"}))`.

## Files changed
- crates/gridops-core/src/fleet/start_health.rs
- crates/gridops-core/src/fleet/registry/start_gate.rs (new)
- crates/gridops-core/src/fleet/registry/mod.rs
- crates/gridops-core/src/fleet/registry/queries.rs
- crates/gridops-core/src/fleet/protocol/query.rs
- crates/gridops-api/src/fleet/enrollment.rs
- crates/gridops-api/src/fleet/query.rs
- crates/gridops-api/src/fleet/mod.rs
- src/features/fleet/use-fleet-action.ts (new)
- src/features/fleet/start-gate-lift.tsx (new)
- src/features/fleet/placement-failures.ts
- src/features/fleet/admin-api.ts
- src/features/fleet/admin-contracts.ts
- src/features/fleet/query-contracts.ts
- src/routes/_app/fleet.machines.$hostId.tsx
- src/routes/_app/fleet.index.tsx
- docs/fleet-api.md
- docs/openapi/gridops-v1.json
- docs/fleet-agent.md
- docs/fleet-automation.md
- scripts/fleet-health-oracle.py
