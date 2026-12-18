# Handoff-T-red: Phase 4 - Lift a machine's start gate early (#397)

**Date:** 2026-12-18
**Branch:** issue-397-start-gate-lift
**Brief / wireframe reviewed:** docs/handoffs/397-brief.md, docs/handoffs/397/wireframe.html, docs/handoffs/397/handoff-D.md, docs/handoffs/397/handoff-A.md

## A precondition
Confirmed: A returned PASS on the plan (Phase 3, docs/handoffs/397/handoff-A.md). There are no block findings. Warnings 1-5 are binding for F; the tests below follow them (the event kind, the response shape, no body / `expectedRevision` / Idempotency-Key / revision bump, option (a) for the health cache).
Note for O: handoff-D's approval line is still blank. These tests pin the wireframe's copy (section 7). If the operator changes that copy, only `tests/start-gate-lift.test.ts` and the `startGateLabel` expectation need new text.

## Tests authored

### Rule (`start_health::start_gate`)
| Test | Pins | Tier | Why this tier |
|---|---|---|---|
| `crates/gridops-core/tests/fleet_start_gate_lift.rs` :: `a_lift_after_the_failures_opens_the_gate_and_three_failures_after_it_close_it_again` | The brief's `evaluate` test, at the rule's read: a `fleet.host.start_gate_lifted` event after the failures opens the gate at once, inside the window. A lift on one machine leaves another gated. Two failures after the lift leave it open; the third closes it with `failures: 3` and `since` = the first failure after the lift, so the three failures before the lift are not counted. | integration (core + SQLite) | The lift is read from `fleet_events` inside `start_gate`. A pure `evaluate` test can't be RED without dictating a new `evaluate` signature, because the existing `last_success` reset already behaves this way. The DB-level test pins the reset every reader shares. The event row is written directly, so this test pins the rule alone. |

### HTTP (real API binary, `crates/gridops-api/tests/fleet_http/`)
| Test | Pins | Tier |
|---|---|---|
| `start_gate_lift::an_operator_lifts_a_gated_machine_and_the_host_read_and_overview_see_it_at_once` | `POST /hosts/{id}/start-gate/lift` (cookie admin, no body) → `200 {status:"lifted", item}`, where `item` is the machine's new read (`projection: "host"`, `startGate: null`). Exactly one `fleet_events` row of kind `fleet.host.start_gate_lifted` (actor `fleet-user`, `created_at` within the request). Exactly one `audit_events` row (same action, target `host`/id, same actor and time). Host read and Overview alert clear at once. `fleet_hosts.revision` and lifecycle unchanged. The events read shows one `start_gate_lifted`. | e2e-API |
| `start_gate_lift::lifting_a_machine_with_no_gate_changes_nothing_and_says_so` | A machine with 2 failures (no gate) → `200 {status:"not_gated", item}`. No audit entry, no event, no revision bump. | e2e-API |
| `start_gate_lift::a_user_with_read_access_only_is_refused_and_the_gate_stays` | Brief: "read access only gets 403". A member with a `host_user_grants` read row (so the full host projection) → `403 forbidden` (fleet envelope, `no-store`). Nothing recorded, gate still set. Also: an unknown machine → `404 not_found`. | e2e-API |
| `start_gate_lift::admission_places_the_waiting_runner_on_a_lifted_machine_at_once` | Admission uses the same gate. A runner waiting with `machines_failing_starts` on the only machine (real agent) is placed there on the next admission pass right after the lift. | e2e-API |
| `token_access::lift_route_negative_matrix` | Scope `fleet:operate`, across the 9-caller matrix (same as retire/recover). Anonymous, malformed, expired, revoked → 401. Demoted owner → 403 with no scope details. Every other scope (`all_but(FleetOperate)`, so `fleet:read` included) → 403 `requiredScope: fleet:operate`. Right scope and cookie → 200 and one lift event. Refusals record no lift. | e2e-API |
| `release_preflight::the_release_preflight_passes_the_start_gate_once_the_release_token_lifts_it` | Pre-flight's `start-gate` check FAILs while gated. The release token (`fleet:read`+`fleet:operate`) lifts it (200 `lifted`, audit `actor_label` names `token: release`). Pre-flight then prints `PASS  start-gate`. | e2e-API + script |

### Fleet health (in-process, `crates/gridops-api/src/fleet/start_gate_lift_health_tests.rs`, mounted `#[cfg(test)]` in `fleet/mod.rs`)
| Test | Pins | Tier | Why |
|---|---|---|---|
| `the_health_warning_is_gone_when_health_is_next_computed_after_a_lift` | Option (a). `GET /fleet/health?window=1h` shows `start-gate:<host>`. The lift (real fleet router) → 200 `lifted`. After the health clock advances 31 s (past `CACHE_TTL_MILLIS`), the next computation has no `start-gate:` concern. | integration (real routers + DB source, test clock) | Only an in-process `AppState::with_fleet_health_clock` can move the health clock (`Harness::with_database_source`). The binary can't. |

### Wire contract (shared fixture)
| Change | Pins | Tier |
|---|---|---|
| `tests/fixtures/fleet-query-contracts.json`: one `eventPages[0]` item of kind `start_gate_lifted` (no target or placement) | Rust `HostEventKindV1::StartGateLifted` round-trips (`crates/gridops-core/tests/fleet_query_contracts.rs`), and zod `hostEventReadV1Schema` accepts it (`tests/fleet-query-contracts.test.ts`). Same precedent as `placement_retried` (#74). `tests/fleet-query-api.test.ts` reads the same page and also goes RED until the zod enum has the kind. | unit (contract) |

### UI (jsdom, `tests/start-gate-lift.test.ts`)
Contract for F: **`src/features/fleet/start-gate-lift.tsx` exports `StartGateLift`, rendered as `<StartGateLift host={HostReadV1} />`.** It holds the visibility rule itself (`projection === "host"` and `startGate` set), so both routes share it. Any other prop must be optional; the test passes only `host`. Rendered with `ConfirmHost` and a `QueryClientProvider`. `sonner` is mocked and `fetch` is stubbed.
| Test | Pins |
|---|---|
| `is offered only on a full machine read while its start gate is set` | The button "Start accepting runners now" shows with a gate. It is absent with no gate (not a disabled button) and absent on a limited (`target`) read. |
| `asks first, with the failure count and when the gate would otherwise lift, and Cancel sends nothing` | Confirmation title exactly `Start accepting runners now?`. The description has the machine name, `4 start failures in the last 15 minutes` (4, so the count comes from the read) and `reconsidered at ${formatDateTime(until)}`. A `Start accepting` button. Cancel → no fetch, no toast. |
| `lifts the gate with a bare POST, says so once, and refreshes every fleet view` | `POST /api/v1/fleet/hosts/{id}/start-gate/lift` with no body and no `Idempotency-Key`. Exactly one `toast.success("build-07 is accepting new runners again.")`, no info or error toast. `invalidateQueries({queryKey: ["fleet"]})`. |
| `tells a machine that was no longer set aside with a neutral notice, not a success` | `not_gated` → exactly one `toast.info("build-07 was already accepting new runners. Nothing changed.")`, no success or error. Views still refetch. This is A's finding 1 behavior: one toast per click, tone set by the result. |
| `reports a refusal and keeps the button for a retry` | 403 → one `toast.error("Only system administrators can do this.")` (via `fleetErrorMessage`). The button stays and is enabled. |
| `says Starting… and is disabled while the lift runs` | Pending label `Starting…`, disabled; it clears after the answer. |

### Changed expectation
- `tests/placement-failures.test.ts`: the `startGateLabel` tail is now `…, or sooner if a start on it succeeds or an operator starts it accepting runners.` (wireframe, section 1 and section 7).

### Helper visibility (test-only)
- `start_retry.rs`: `overview_alerts` and `start_gate_alerts` are now `pub(super)` so that `start_gate_lift.rs` reuses them instead of copying them.
- `fleet_http.rs`: registers `mod start_gate_lift`.

### Left to existing tests (no new test needed)
- `access.rs` `the_documented_matrix_lists_exactly_the_registered_routes` / `the_documented_scopes_are_the_token_scope_table` and `token_access::every_route_in_the_documented_matrix_behaves_as_documented` enforce F's `router()`, `TOKEN_SCOPED_ROUTES` and `docs/fleet-api.md` rows.
- `eventLabel` is a `Record<HostEventReadV1["kind"], string>`, so typecheck forces a label once the zod enum gains the kind. U checks the copy ("Start gate lifted").
- Placement on both routes (inside the machine page's callout, and in the list's status cell outside the row link) is not rendered headless. U walks it live.

## RED confirmation

Commands (each run under the run's build env and process guard):

1. `cargo test -p gridops-core --test fleet_start_gate_lift`
```
thread 'a_lift_after_the_failures_opens_the_gate_and_three_failures_after_it_close_it_again' panicked at crates/gridops-core/tests/fleet_start_gate_lift.rs:115:5:
assertion `left == right` failed: a lift after the failures did not open the gate
  left: Some(StartGate { failures: 3, since: 1797629084470, until: 1797629984470 })
 right: None
```
The precondition (gated with 3 failures) passed. The lift is ignored today. This is the right reason.

2. `cargo test -p gridops-core --test fleet_query_contracts`
```
---- shared_browser_query_responses_roundtrip_without_aliases_or_version_drift stdout ----
Error: unknown variant `start_gate_lifted`, expected one of `enrollment_issued`, … `command_changed`, `other`
```

3. `cargo test -p gridops-api --bin gridops-api start_gate_lift_health_tests`
```
panicked at crates/gridops-api/src/fleet/start_gate_lift_health_tests.rs:69:5:
assertion `left == right` failed: {"code":"not_found","details":null,"message":"Fleet resource was not found",…}
  left: 404
 right: 200
```
The pre-lift health read showed `start-gate:<host-e>` (the assert at :55-58 passed). The route does not exist yet.

4. `cargo test -p gridops-api --test fleet_http -- start_gate_lift:: lift_route_negative_matrix the_release_preflight_passes_the_start_gate_once`: 6 run, 6 failed, each on the lift call after its preconditions passed:
```
start_gate_lift::an_operator_lifts_…            start_gate_lift.rs:132  left: 404 right: 200   (gate + Overview alert seen first)
start_gate_lift::lifting_a_machine_with_no_gate… start_gate_lift.rs:203  left: 404 right: 200
start_gate_lift::a_user_with_read_access_only…  fleet_http.rs:369 (error helper)  left: 404 right: 403
start_gate_lift::admission_places_…             start_gate_lift.rs:317  left: 404 right: 200   (machines_failing_starts seen first)
token_access::lift_route_negative_matrix        token_access.rs:132     …/start-gate/lift left: 404 right: 401
release_preflight::…_release_token_lifts_it     release_preflight.rs:258 left: 404 right: 200  (FAIL start-gate seen first)
```

5. `npx vitest run` (full suite): 3 failed tests and 1 failed file. Everything else passes.
```
FAIL tests/placement-failures.test.ts > … reads why a machine takes no new runners, and when it is reconsidered
  Expected: "… or sooner if a start on it succeeds or an operator starts it accepting runners."
  Received: "… or sooner if a start on it succeeds."
FAIL tests/fleet-query-contracts.test.ts > … round trips every version-one fixture response
  ZodError: invalid_value at items[4].kind (start_gate_lifted not in the enum)
FAIL tests/fleet-query-api.test.ts > … uses same-origin no-store GETs for all eight routes
  FleetRequestError: Fleet returned an invalid response.   (same fixture page, same enum)
FAIL tests/start-gate-lift.test.ts
  Error: Failed to resolve import "../src/features/fleet/start-gate-lift". Does the file exist?
```
`tests/start-gate-lift.test.ts` fails because the shared component F will create doesn't exist yet. That module is the feature (the TS2307 case the role doc expects at Phase 4). To prove the test itself is sound and not a harness error, I ran it once against a throwaway minimal `StartGateLift` stub. The stub lived in the session scratchpad (never in the worktree), and a scratch vitest config aliased the import to it. All 6 tests passed. Then I deleted the stub and config.

Static checks on what I wrote:
- `cargo fmt --all -- --check`: clean.
- `cargo clippy -p gridops-core -p gridops-api --all-targets -- -D warnings`: clean on every target once `clippy::unused_async_trait_impl` is allowed. Without that, clippy stops on 5 errors in production code that predates this change (`resources/route_security.rs:16`, `fleet/enrollment.rs:46`, `fleet/boundary.rs:78`, `gridops-host-agent/src/{native.rs:206,helper.rs:208}`). That lint is new in the local toolchain, rustc 1.98.1. I touched none of those files.
- `npx eslint tests/start-gate-lift.test.ts tests/placement-failures.test.ts --max-warnings=0`: clean.
- `npx tsc --noEmit`: in `tests/`, only `TS2307 '../src/features/fleet/start-gate-lift'` (expected; left for F). `src/` errors come from the missing generated `routeTree.gen` in a fresh checkout and are unrelated.

## Ready for F
Confirmed: RED is valid. Every new or changed test fails on the missing feature (lift route 404, lift ignored by `start_gate`, `start_gate_lifted` kind unknown on both sides, `startGateLabel` tail, missing `StartGateLift` module), and no test fails on a setup error. F may implement against these tests. Named contract points F must meet:
- stored kind `fleet.host.start_gate_lifted` in `fleet_events.kind` and `audit_events.action` (target `host`), through `audit_and_event`;
- wire kind `start_gate_lifted`;
- response `200 {status: "lifted" | "not_gated", item: <HostReadV1>}`, no request body, no revision bump;
- `src/features/fleet/start-gate-lift.tsx` → `StartGateLift({ host })`;
- toast copy and tone per the wireframe (`toast.success` / `toast.info` / `toast.error`).

Phase 6 follow-up I'll author: a direct unit test of `useFleetAction`'s result-dependent form once F has chosen its shape (A finding 1). Its behavior is already pinned through the component test.
