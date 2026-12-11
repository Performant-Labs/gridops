# Handoff-S: Retry the registration-material fetch and report a transient failure as retryable (#339)

**Date:** 2026-12-11
**Branch:** fix/339-bootstrap-retry
**Issue:** #339
**Handoff-T reviewed:** `docs/handoffs/0339-bootstrap-retry/handoff-T-green.md` (and `handoff-T-red.md`)
**Handoff-A reviewed:** `docs/handoffs/0339-bootstrap-retry/handoff-A-dup.md`
**Handoff-F reviewed:** `docs/handoffs/0339-bootstrap-retry/handoff-F.md`
**Brief:** `docs/handoffs/0339-bootstrap-retry/brief.md`
**Operator-facing report:** none. This change has no visual surface.

## A precondition
Confirmed. `handoff-A-dup.md` returned PASS, with three `warn` findings, each a documented and deliberate divergence. The run has no plan-stage `handoff-A.md`. T-red recorded the same and took the brief as the approved plan. That is not blocking.

## T precondition
Confirmed. `handoff-T-green.md` reports zero blocking issues. It lists one advisory, the unrelated timing flake `fleet::health::tests::concurrent_misses_on_every_window_share_one_live_reading`. The tree at HEAD differs from what T ran only by the A-dup handoff (`git diff 42c1952 HEAD` lists `decisions.md` and `handoff-A-dup.md`).

## Browser and visual-diff preconditions
Not applicable. The change touches `gridops-core`, `gridops-host-agent`, `gridops-api` tests, `CHANGELOG.md` and `docs/fleet-agent.md`. No page, component or style is touched, so there are no visual diffs and no HTML report.

## Preview / spec sanity check
There is no preview. The spec is the issue's Problem, Fix and Acceptance, read together with the brief. Three tensions, all resolved or flagged:
- **Acceptance 2 says `dependency`.** The issue's own Fix (2) and (3), and the brief, say `control_plane`. `dependency` is counted by the gate, which Fix (3) forbids. The brief resolves it explicitly, and F and T both followed it. Not a hold. The issue's Acceptance 2 wording should be corrected when the issue is closed.
- **Fix (2) asks for "a diagnostic naming the registration-material fetch".** The brief allows one protocol addition, `FailureCode::ControlPlane`. The wire `DiagnosticReference` is only an id plus a closed `DiagnosticCode`, and no existing code names this fetch. Meeting the issue literally needs a second protocol addition, which the brief rules out. F did not list this omission under "Deviations", so I record it here. See the advisory notes. Not a hold, because F followed the brief.
- **Fix (1) says retry "timeouts".** The agent's client timeout is 30 s and the reconciler's start deadline is 30 s (`START_COMMAND_DEADLINE_MILLIS`). A fetch that hangs to its timeout therefore cannot be retried in time. F disclosed it. See the advisory notes.

## Spec compliance

| Requirement | Checked how | Compliant |
|---|---|---|
| Fix 1: retry 5xx, timeouts, connection errors; a 4xx is final | `supervisor.rs` `Supervisor::registration` retries only `ClientError::Unavailable`. `Client::exchange` maps `.send()` errors, 5xx and 429 to `Unavailable`. Any other 4xx, with or without a fleet error body, is final (`Refused`, `Rejected`, `Unauthenticated`). | YES. Timeouts are retried only when time is left (see advisory). |
| Brief: back-off 1 s, doubling to 4 s; stop when less than 8 s of the envelope's deadline remain; deadline read from the envelope | Constants 1 s, 4 s and 8 s. `command["deadline_at"]` is read per command, with no hard-coded 30 s. The room check counts the back-off before the next fetch, and a missing deadline means no retry. | YES |
| Brief: INFO per retry, one WARN at the end | `tracing::info!` per retry and `tracing::warn!` once. The 4xx path logs one WARN too. AC2 asserts the counts. | YES |
| Fix 2: material missing because the fetch failed becomes `control_plane`, retryable | `Registration::Unavailable` makes `dispatch::execute` replace the runtime's `Failed` with `Failed { ControlPlane, retryable: true }`. The runtime is still called with no material, so Docker removes the Prepare-staged folders (evidence.md, `docker.rs:184-191`; the helper socket forwards `call`). Docker and native both refuse a start with no material before they touch anything (`docker.rs:203-207`, `native.rs:96-99`), so nothing else runs. | YES |
| Fix 2: material refused (4xx) keeps a non-retryable code | `Registration::Absent` leads to `configuration, false`, one fetch. AC3 covers a body-less 403 and a real 404. | YES |
| Fix 2: invalid material keeps `Configuration` | No change in `docker.rs` or `native.rs`. The AC4 guard passes. | YES |
| Fix 2: "a diagnostic naming the registration-material fetch" | `diagnostic: None`. The agent log names "registration material". | PARTIAL, per the brief's one-addition rule. Advisory. |
| Fix 3: the gate never counts `control_plane`; `retry_failed_start` still retries it | `start_health::is_start_failure` excludes `control_plane`. The new `is_retryable_start_failure` is used only by `retry.rs`. A grep of every caller shows the gate, `fleet_health::hour` and `health_live` use the gate predicate, and no second copy of the code list exists in SQL or TS. | YES |
| Fix 3 and brief: each of the five other gate inputs gets a verdict | The handoff-F table. I checked it against `registry/commands.rs` (`agent_reported`, `settle_unreceived`, `undeliverable_cause`): the recorded detail has no field that tells a server-side cause. Evidence: the `session` value, delivered, attempts, `elapsed_ms`, `allowed_ms`. The server records none of its own 5xx answers. "Keep today's behaviour, say so" is what the brief requires. | YES |
| Fix 4 / brief: every `failed(...)` site is a row | I enumerated the `FailureCode::`, `failed(` and `refused(` sites in `crates/gridops-host-agent/src` and compared. Every site is in a row or in an itemised group. The remaining hits are the `failed` helper definitions. Only the fetch changed. `refused(Deadline)` and `shared_runner`'s folder creation are kept and flagged, with reasons. | YES |
| AC1: 503 twice, then the material, no failure | `a_bootstrap_fetch_answered_503_twice_then_the_material_starts_the_runner` | YES |
| AC2: 503 until the deadline gives `control_plane` and the server retries | `a_bootstrap_fetch_failing_until_the_deadline_...` | YES, with `control_plane` per the brief |
| AC3: 404 or 403 is not retried | `a_bootstrap_fetch_refused_with_a_4xx_is_not_retried` | YES |
| AC4: invalid material stays `configuration, false` | `material_that_arrived_but_is_invalid_is_still_a_configuration_failure` | YES |
| AC5: each changed site has a transient-case test | One site changed. AC1, AC2 and AC6 cover it. | YES |
| AC6: three 503s on one machine leave its gate open, each start is retried | `three_bootstrap_outages_on_one_machine_leave_its_start_gate_open_and_each_start_is_retried` (gate read null, three `Retried`, three replacements placed on that machine) | YES |
| AC7: each changed gate input has a server-caused and a machine-caused case | The changed input is `control_plane`. `the_control_planes_failures_never_close_a_machines_start_gate` holds both: six `control_plane` leave the gate open, three `dependency` close it, and the mix closes it with three counted. | YES |
| AC8 and brief: deploy order, server first | CHANGELOG **Upgrading** entry, a docs paragraph, and the `FailureCode` doc comment. The PR body's deploy section is O's to write (text below). | YES |
| `docs/fleet-agent.md`: one short paragraph on the retry and how a failed fetch is reported | Added under "When runners fail to start on a machine". It is accurate against the code. | YES |
| Public repo: no private host, tailnet or account names | I scanned the diff and the run's handoff files. Clean. One advisory about a local cache path in `handoff-T-red.md`. | YES |

## Quality audit

| Area | Result | Notes |
|------|--------|-------|
| API consistency | N/A | No HTTP route changes. One wire value is added, `control_plane`. |
| Error handling | PASS | 4xx is final, 5xx, 429, timeouts and connection errors are retried within the room rule, and invalid material stays `configuration`. `Bootstrap`'s `Debug` is redacted, and `exchange` strips the URL from transport errors. |
| UI/UX match to spec | N/A | |
| Accessibility | N/A | |
| Architecture gate | PASS | `handoff-A-dup.md` PASS. No conflict between my findings and A's verdict. |
| Code organization | PASS | The change is extended in place (`registration`, `exchange`, `start_health.rs`). No dead code, TODOs or commented-out code. The `millis()` helper is small and local. |
| Security | PASS | No secrets logged, and the credential is read per fetch from the session's watch receiver (the guard is dropped before the await). No new input surface. |
| Performance | PASS | The retry blocks the poll loop for at most about 22 s per start, with a 30 s deadline, and only during an outage. A batch of starts behind it degrades to a fast `control_plane`, which the server retries. The loop already ran commands one at a time. |
| Visual regression | N/A | |
| Naming consistency | PASS | `control_plane` and `ControlPlane` follow the neighbouring codes. `is_retryable_start_failure` sits beside `is_start_failure`. |
| Test quality (`testing/test-quality.md` section 7) | **FAIL** | One test fails the rubric. See below. |

## Test-quality audit (section 7 rubric, every test in the diff)

| Test | One behaviour | Fails alone, right reason | Tier and non-duplicative | Behavioural | Result |
|---|---|---|---|---|---|
| `bootstrap_retry::a_bootstrap_fetch_answered_503_twice_...` (AC1) | yes | yes | integration; only a real session reaches the retry loop | yes | keep |
| `bootstrap_retry::a_bootstrap_fetch_failing_until_the_deadline_...` (AC2) | yes (a fetch that never gets through) | yes | integration; timing, logs and the server's retry are only observable end to end | yes | keep |
| `bootstrap_retry::a_bootstrap_fetch_refused_with_a_4xx_is_not_retried` (AC3) | yes | yes | integration | yes | keep |
| `bootstrap_retry::three_bootstrap_outages_...` (AC6) | yes (the gate stays open across three) | yes | integration; the brief names it required | yes | keep |
| `fleet_start_gate_cause::control_plane_is_a_failure_code_on_the_wire` | yes | yes (a rename changes the deployed contract) | unit, cheapest | yes | keep |
| `fleet_start_gate_cause::the_control_planes_failures_never_close_a_machines_start_gate` (AC7) | yes | yes | core integration through `start_gate` | yes | keep |
| `fleet_start_gate_cause::the_gates_other_inputs_still_count_as_recorded_today` | no: five inputs in one | **no: a sibling fails first** | **no: duplicates an existing unit test** | yes | **delete** |
| `docker_runtime::material_that_arrived_but_is_invalid_is_still_a_configuration_failure` (AC4) | yes | yes | integration with the stand-in `docker` | yes | keep |

### Finding S-1 (blocking, test-only): `the_gates_other_inputs_still_count_as_recorded_today`
`crates/gridops-core/tests/fleet_start_gate_cause.rs:161-250` fails rubric items 2 and 3 and the section 3 fan-out rule:
- **Duplicate signal.** The five inputs it pins (`agent_session_lost`, `host_epoch_changed`, `start_deadline_expired`, `prepare_deadline_expired`, `agent_outcome_unknown`) are already asserted as counted by the existing unit test `only_failures_the_machine_could_have_caused_count` (`crates/gridops-core/src/fleet/start_health.rs:253-272`; the same lines exist at the base commit 3d7cca4). The reason-string round trip it also depends on is pinned by `failure.rs::reason_codes_are_stable_and_round_trip` (`failure.rs:263`). If the gate stopped counting any of these inputs, the unit test fails first, so this test adds no independent signal.
- **Fan-out.** It runs 11 detail shapes through 5 branches. `is_start_failure` reads only `reason`, plus `agent_code` for `agent_reported`. So the 4 uncertain codes, the 3 `session` values and the 2 prepare shapes each go through one branch. The extra fields in the shapes (`session`, `delivered`, `attempts`, `elapsed_ms`) are never read by any predicate.
- **No changed behaviour.** The sweep changed none of these five inputs. The brief and AC7 ask for tests only on inputs the sweep changes, and the verdict for the others goes "in the verdict table", which F did. A change with no behavioural delta earns no new tests (section 5).

T wrote it in RED to stop F guessing. That was reasonable then, and it has no standing value now.

**Required change (T only, no production code):**
1. Delete `the_gates_other_inputs_still_count_as_recorded_today` and its doc comment from `crates/gridops-core/tests/fleet_start_gate_cause.rs`.
2. Remove what only it used, so clippy `-D warnings` stays green: the `forget_failures` helper (line 62), the `PlacementFailureReason` import (line 12), and the module-doc sentence about the other inputs (lines 6-8). Keep `FailureCode`, `start_health`, `Value`, `json` and the rest, which the two surviving tests use.
3. Leave the five inputs' verdicts to the handoff-F table. No replacement test is needed, because the existing unit test already pins them.

Re-run `cargo fmt --all -- --check`, clippy as CI runs it, and `cargo test --locked -p gridops-core --test fleet_start_gate_cause`. The two remaining tests must pass.

### Non-blocking test notes
- In `the_control_planes_failures_never_close_a_machines_start_gate`, the six-step loop's first two iterations can't close a 3-failure gate in any implementation, and iterations 3 to 6 share a branch. One check at 6 would do. Leave it if T prefers; it is cheap.
- In the AC4 guard, "not JSON" and "an unknown kind" both fail the same `serde_json::from_str::<Material>` check. They are one branch, and only the mode-mismatch case reaches the match arm. AC4 is an issue acceptance criterion, so I leave it as it is.
- The AC2 test is about 13 s because it must run to the deadline. That is justified by the timing it pins.

## Scope check
F delivered the brief's scope and nothing more: one protocol value, the gate and retry decoupling, the agent's retry and the dispatcher's fetch-failure answer, a narrow client change that only `bootstrap` opts into, the docs paragraph, and the CHANGELOG entries (a fix PR's release notes, which Acceptance 8 calls for). No drive-by edits. The test-support edits are two `pub(super)` visibility changes. Under-delivery: only the diagnostic text, which the brief's one-addition rule blocks (advisory).

## Verdict

REWORK. Production code is correct against the spec and the brief. One test must go.

1. **S-1.** Delete `the_gates_other_inputs_still_count_as_recorded_today` and the helper, import and doc text it alone used, in `crates/gridops-core/tests/fleet_start_gate_cause.rs`, as described above.

TEST-ONLY: no `src/` change required. `reworkKind: test-only`, files: `crates/gridops-core/tests/fleet_start_gate_cause.rs`.

## Advisory notes (non-blocking; for O's PR body and follow-ups)
- **Suggested PR-body deploy section (Acceptance 8).** "Deploy order: ship the server first. An agent from this release can report a failed start as `control_plane`, which an older GridOps does not accept, so no such agent may run against an older server. To roll back, roll the agents back first, then the server." The PR body also needs `Closes #339`.
- **The issue's diagnostic.** Fix (2) wants a diagnostic naming the registration-material fetch. The wire `DiagnosticCode` is closed, so the PR body should say it is not met: the code `control_plane`, the docs, and the agent's `registration material` log lines carry the cause instead. If the operator wants the diagnostic, it is a second protocol addition for a follow-up.
- **A fetch that hangs.** In production, with a 30 s start deadline and a 30 s client timeout, a fetch that hangs to its timeout is not retried: the start ends `deadline`, counted and retried, as before. Fast failures are fixed, which is the incident's case (a quick 503). Capping each fetch's timeout at the room left would fix the rest, but it changes the pinned `recovery::host_recovers_when_its_agent_gets_a_start_too_late_to_run`. A follow-up decision.
- **The replacement rule is broad.** `execute` turns any `Failed` answer to a no-material start into `control_plane`. Docker and native can only answer `configuration` there, but an unreachable helper socket (`dependency, true`) or `unsupported` would be reported as the control plane's. Replacing only `Configuration, false` would not mask them. Unlikely, and harmless today.
- **The other flagged follow-ups.** `dispatch.rs` `refused(Deadline)` keeps counting, and `shared_runner`'s folder creation stays `configuration, false`. Both are reasoned in handoff-F.
- **Issue wording.** Correct Acceptance 2 (`dependency` should read `control_plane`) when closing #339.
- **Hygiene.** `handoff-T-red.md` records a local build-cache path that names the run's machine user. It is not product code, docs or a test, and the brief's rule is about host, tailnet and account names. If handoffs are published, scrub it.
