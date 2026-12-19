# Handoff-T-green: Phase 6 - Lift a machine's start gate early (#397)

**Date:** 2026-12-18
**Branch:** issue-397-start-gate-lift
**Issue:** #397
**Handoff-F reviewed:** docs/handoffs/397/handoff-F.md
**Handoff-T-red:** docs/handoffs/397/handoff-T-red.md

## GREEN confirmation
Every command ran under the run's build env and process guard. Machine state was GREEN.

- `cargo test -p gridops-core -p gridops-api`: every `test result` line is `ok`, 0 failed.
  Bin 209 passed / 4 ignored (incl. `start_gate_lift_health_tests::the_health_warning_is_gone_when_health_is_next_computed_after_a_lift`);
  `fleet_http` 188 passed / 1 ignored (incl. all 4 `start_gate_lift::*`, `token_access::lift_route_negative_matrix`,
  `release_preflight::the_release_preflight_passes_the_start_gate_once_the_release_token_lifts_it`);
  core lib 454 passed / 1 ignored; `fleet_start_gate_lift` 1/1; `fleet_query_contracts` 2/2; `control_plane_contracts` 42/42.
- `npx vitest run`: 77 files, 776 tests passed (F's 76 files / 773, plus my new file, 3 tests).
- Same results as F reported; no discrepancy.

**Spot-check that tests fail when behavior is removed.**
- The rule: the Phase 4 RED run already proved `fleet_start_gate_lift` fails while `start_gate` ignores the lift (see handoff-T-red.md).
- The hook: I removed the `invalidateQueries` call from `use-fleet-action.ts` and re-ran. 4 tests failed (2 in `use-fleet-action.test.ts`, 2 in `start-gate-lift.test.ts`). I restored the file with `git checkout`; the worktree holds no production change.

## Test change in this phase (the one I own)
- New `tests/use-fleet-action.test.ts` (3 tests, jsdom): the follow-up I promised in handoff-T-red. It pins the **plain-string** form of `useFleetAction().run`, which every existing machine action on the page still uses and which nothing else pinned after the hook moved and gained its result form:
  - one `toast.success` with exactly that message, no info or error toast, `invalidateQueries({queryKey:["fleet"]})`, `pending` back to null;
  - a rejected action: one `toast.error` with the error text, no success toast, still refreshes;
  - `pending` is the action id while it runs and clears after.
  The result form (`toast.info` for `not_gated`) stays pinned through the component in `tests/start-gate-lift.test.ts`; I did not duplicate it.
- No other test changed. F flagged none as wrong.
- ESLint (`react-hooks/globals`) rejected my first draft (reassigning an outer variable in render); the probe now hands the value over in an effect.

## Tier 1 results
| Check | Command | Result |
|---|---|---|
| Rust tests | `cargo test -p gridops-core -p gridops-api` | PASS (0 failed) |
| Frontend tests | `npx vitest run` | PASS 776/776 |
| Typecheck | `npx tsc --noEmit` | PASS (exit 0) |
| Lint (TS) | `npx eslint src tests --max-warnings=0` | PASS |
| Format | `cargo fmt --all -- --check` | PASS |
| Clippy | `cargo clippy -p gridops-core -p gridops-api --all-targets -- -D warnings -A clippy::unused_async_trait_impl` | PASS. The allowed lint fires only in files this change doesn't touch (same as F and T-red) |
| Build | `npx vite build` | PASS |
| OpenAPI | `npx redocly lint docs/openapi/gridops-v1.json` | valid, 72 warnings (F: base 71 plus the `operation-operationId` every operation has) |
| Oracle syntax | `python3 -I -m py_compile scripts/fleet-health-oracle.py` | PASS (I restored the tracked `.pyc` it rewrote) |
| Server + API smoke | `fleet_http` runs the real `gridops-api` binary and checks status codes for the lift route | PASS |

## Tier 2 results
- **Coverage per criterion:** PASS, see below.
- **Test quality:** PASS. Each test names one behavior and fails alone for its own reason. Tier choice: rule at core+DB, HTTP at e2e-API, health in-process (only place the health clock can move), wire parity at the shared fixture, UI at component tier. The one overlap, `invalidateQueries`, is checked by both the hook test (string form) and the component test (lift); it is one line of assertion and each guards a different caller, so I kept both. Proportionate: 12 tests for 1 rule, 1 route, 1 event kind, 1 component.
- **Type safety:** PASS. `tsc` clean, no `any` in changed files (`grep` of the diff). The response is a status-tagged enum on the Rust side and a zod enum plus `hostReadV1Schema` on the TS side.
- **Error handling:** PASS. 401 / 403 / 404 / not_gated / client refusal are all tested.
- **Data integrity:** PASS. One transaction does the admin check, the host check, the gate read and `audit_and_event`. No gate: nothing is written (test checks no event, no audit, no revision bump). Unknown or deleted host: 404. A lift and a later failure share a millisecond only if the failure is not counted, the same tie-break as a successful start (`evaluate` floor is `last + 1`).
- **API contract:** PASS. `200 {status, item}`, no body, route in `router()` and `TOKEN_SCOPED_ROUTES`, both fleet-api.md tables (the `access.rs` matrix tests enforce this and pass), OpenAPI path, wire kind `start_gate_lifted` round-trips Rust and zod.
- **Security:** PASS. `FleetWriteUser<Operate>` plus `ensure_system_admin`. A member with only a read grant gets 403 and nothing is recorded. The 9-caller token matrix passes.
- **Migration safety:** N/A. No schema change; the lift read uses the existing `fleet_events_host_kind_time_idx`.
- **Playwright:** the repo's suite is `tests/a11y` (needs a live seeded server). I did not run it. It does not cover the lift button, and the headless suites can't see client behavior: **U must walk the button live on both the machine page and the machine list** (placement inside the callout, and outside the row link in the list), the confirmation text and the events row "Start gate lifted".
- **Evidence appendix:** `docs/handoffs/397/evidence.md` already lists every unchanged-source fact the tests rely on (audit/event write, token label, admin check, the gate readers, the 30 s health cache, dialog title split, 403 copy, no-body client). I added nothing.

## Acceptance criteria status
- Rule: a lift after the failures clears the gate; three failures after it set it again: PASS (`fleet_start_gate_lift::a_lift_after_the_failures_opens_the_gate_…`; existing `evaluate` test covers the pure reset).
- API requires `fleet:operate`; read-only user gets 403: PASS (`lift_route_negative_matrix`, `a_user_with_read_access_only_is_refused_and_the_gate_stays`).
- Records a `start_gate_lifted` event with who and when, plus an audit entry: PASS (`an_operator_lifts_a_gated_machine_…`).
- A machine with no gate is unchanged and says so: PASS (`lifting_a_machine_with_no_gate_changes_nothing_and_says_so`).
- Host read and Overview alert clear at once: PASS (same test). Admission: PASS (`admission_places_the_waiting_runner_…`). Pre-flight: PASS (`the_release_preflight_passes_…`). Health warning gone on next computation: PASS (`the_health_warning_is_gone_when_health_is_next_computed_after_a_lift`).
- UI: button only for operators and only while gated; confirmation shows failures and end time: PASS at component tier (`tests/start-gate-lift.test.ts`, 6 tests). Route placement is U's.
- Events list shows the lift: PASS for the wire (`start_gate_lifted` in the contract fixture, events read in the HTTP test); the label copy is U's.
- Docs and oracle: PASS (docs rows enforced by the matrix tests; oracle docstring lists the simplification).

## Blocking issues
None.

## Advisory notes
- Handoff-D's design approval line is still blank, so the copy is the wireframe's. If the operator changes it, only `tests/start-gate-lift.test.ts`, the `startGateLabel` expectation in `tests/placement-failures.test.ts` and `placement-failures.ts` change.
- A read-grant-only user sees the button and gets 403 (accepted in the brief and A's warning 5).
- `git ls-files` tracks `scripts/__pycache__/*.pyc`; running py_compile rewrites it. Not this change's concern.
- Clippy still needs `-A clippy::unused_async_trait_impl` for older code (rustc 1.98.1).
