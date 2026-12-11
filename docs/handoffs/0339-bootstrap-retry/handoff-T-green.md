# Handoff-T-green: Phase 7 - Retry the registration-material fetch (#339)

**Date:** 2026-12-11
**Branch:** fix/339-bootstrap-retry
**Issue:** #339
**Handoff-F reviewed:** docs/handoffs/0339-bootstrap-retry/handoff-F.md
**Handoff-T-red:** docs/handoffs/0339-bootstrap-retry/handoff-T-red.md

## Test repair (F's "Tests that look wrong")
F flagged five clippy findings (`doc_markdown`, `items_after_statements`) in my new test code. I fixed them; no behaviour changed:
- `crates/gridops-core/tests/fleet_start_gate_cause.rs`: `GridOps` in backticks in the module doc; `use PlacementFailureReason as R;` moved to the top of `the_gates_other_inputs_still_count_as_recorded_today`.
- `crates/gridops-api/tests/fleet_http/bootstrap_retry.rs`: `GridOps` in backticks in the module doc.
- `crates/gridops-host-agent/tests/docker_runtime.rs`: `GridOps` in backticks in the new test's doc comment (two spots).
No production file was touched by me.

## GREEN confirmation
Run under the run's build env and process guard.
- `cargo test --workspace --locked --no-fail-fast`: passed=1592 failed=1 ignored=8. The one failure is `gridops-api` bin `fleet::health::tests::concurrent_misses_on_every_window_share_one_live_reading` (a 200 ms coalescing-timing test, same one F reported). It touches no changed code, passes 3 of 3 when run alone (0.6 s each) and F's full run passed it; it flakes only under the loaded parallel run. Not blocking (advisory).
- Authored tests, all `ok`: `fleet_start_gate_cause` (3), `fleet_http bootstrap_retry` (4), `docker_runtime::material_that_arrived_but_is_invalid_is_still_a_configuration_failure`, and the pinned `recovery::host_recovers_when_its_agent_gets_a_start_too_late_to_run`.
- Mutation spot-check: removing `|| code == CONTROL_PLANE` from `start_health.rs` (the gate stops excluding `control_plane`) made `the_control_planes_failures_never_close_a_machines_start_gate` and `three_bootstrap_outages_on_one_machine_leave_its_start_gate_open_and_each_start_is_retried` FAIL. The mutation was reverted (`git checkout`); the tree has only my test edits.

## Tier 1 results
- `cargo fmt --all -- --check`: FMT-OK. PASS.
- `cargo clippy --workspace --all-targets --locked --keep-going -- -D warnings -A clippy::unused_async_trait_impl`: finished with no findings. PASS (was red on five test-code findings before my repair).
- Build/compile: PASS (workspace test build). Existing tests: PASS apart from the unrelated flaky test above.
- Server start / API smoke: covered by the `fleet_http` suite (174 passed, incl. the four new tests). PASS.

## Tier 2 results
- Coverage per acceptance criterion: PASS (see below).
- Test quality: each test names one behavior; the four `fleet_http` tests cover distinct paths (503-then-success, deadline exhaustion -> `control_plane` + retried, 4xx not retried, gate stays open over three outages); the core tests split wire value / gate exclusion / other inputs unchanged; the docker test pins the invalid-material guard. No redundant tests found; proportionate. PASS.
- Type safety: no `any`-style casts; clippy clean. PASS.
- Error handling: 4xx final, 5xx/429/timeouts retried, invalid material stays `configuration`. PASS.
- API contract: new wire value `control_plane` pinned by `control_plane_is_a_failure_code_on_the_wire`. PASS. OpenAPI/JSON schema impact: none beyond the enum value; deploy order (server first) is in CHANGELOG and docs.
- Migration safety: none added by this change. N/A.
- Security: no new inputs/auth surface; agent keeps using the session credential per fetch. PASS.
- Playwright: not part of this change (host-agent/core/API only). N/A; no UI surface.
- Evidence appendix: `evidence.md` carries F's verbatim excerpts for the unchanged-code facts the tests rely on (docker start cleanup, no-material refusal, helper socket). I found no further unchanged-code fact my tests depend on. PASS.
- Cross-check of F's results: F's commands reproduced (fmt, targeted tests, workspace); the one flaky test is the same one F saw. Only difference: F's clippy was red on test code, now green.

## Acceptance criteria status
- AC1/AC2 (503 retried, material then starts runner; fetch failing to deadline -> `control_plane`, retryable): PASS, `bootstrap_retry` tests 1 and 4.
- AC3 (4xx not retried): PASS, `a_bootstrap_fetch_refused_with_a_4xx_is_not_retried`.
- AC4 (invalid material stays `configuration`): PASS, `material_that_arrived_but_is_invalid_is_still_a_configuration_failure`.
- Gate never counts `control_plane`, retry still happens: PASS, `the_control_planes_failures_never_close_a_machines_start_gate` and `three_bootstrap_outages_...`.
- Other gate inputs keep counting as recorded (verdict table in handoff-F): PASS, `the_gates_other_inputs_still_count_as_recorded_today`.
- Wire value: PASS, `control_plane_is_a_failure_code_on_the_wire`.
- Deploy order (server first, rollback agents then server): CHANGELOG Upgrading entry and docs paragraph present; the PR body's deploy section is still for O/S to write.
- Issue wording `dependency` in Acceptance 2 resolved as `control_plane` per the issue's Fix (2) and the brief (as T-red recorded).

## Blocking issues
None.

## Advisory notes
- Flaky `concurrent_misses_on_every_window_share_one_live_reading` under a loaded parallel workspace run; pre-existing and unrelated.
- Known issues F listed stay open as follow-ups: a fetch that hangs to the client's 30 s timeout still ends `deadline`; `refused(Deadline)` and `shared_runner` folder creation keep their classification.
- The PR body must carry the deploy section and `Closes`/`Refs #339`.

## Test-only rework round (S finding S-1)

S returned REWORK: `the_gates_other_inputs_still_count_as_recorded_today` duplicated `start_health.rs::only_failures_the_machine_could_have_caused_count` (which exists at base), re-pinned the reason round trip already covered by `failure.rs::reason_codes_are_stable_and_round_trip`, fanned 11 detail shapes through 5 branches, and guarded no changed behaviour.

Changed, in `crates/gridops-core/tests/fleet_start_gate_cause.rs` only (no production code):
- Deleted `the_gates_other_inputs_still_count_as_recorded_today` and its doc comment.
- Removed what only it used: the `Database::forget_failures` helper, the `PlacementFailureReason` import, and the module-doc sentence about the other inputs.
- Did not apply S's two optional trims (the six-step loop in the AC7 test, and the AC4 guard cases); they are non-blocking.

Re-run results (under the process guard):
- `cargo fmt --all -- --check`: PASS.
- `cargo clippy --locked -p gridops-core --all-targets -- -D warnings`: PASS, no warnings.
- `cargo test --locked -p gridops-core --test fleet_start_gate_cause`: 2 passed, 0 failed (`control_plane_is_a_failure_code_on_the_wire`, `the_control_planes_failures_never_close_a_machines_start_gate`).
- `cargo test --locked -p gridops-core --lib start_health`: 6 passed, including the base-existing `only_failures_the_machine_could_have_caused_count`, which now alone covers the other gate inputs.

No blocking issues. No UI surface: U is N/A.
