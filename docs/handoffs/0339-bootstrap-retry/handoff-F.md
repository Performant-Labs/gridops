# Handoff-F: Phase 6 - Retry the registration-material fetch and report a transient failure as retryable

**Date:** 2026-12-11
**Branch:** fix/339-bootstrap-retry
**Issue:** #339

## What was done
- `crates/gridops-core/src/fleet/protocol/outcomes.rs`: adds `FailureCode::ControlPlane` (wire `control_plane`). This is the brief's one protocol addition.
- `crates/gridops-core/src/fleet/start_health.rs`:
  - `is_start_failure` no longer counts an `agent_reported` failure whose `agent_code` is `control_plane`;
  - adds `is_retryable_start_failure`, which is `is_start_failure` plus `control_plane`. This decouples the retry from the gate.
- `crates/gridops-core/src/fleet/retry.rs`: `retry_failed_start` refuses on `!is_retryable_start_failure` instead of `!is_start_failure`. The `NotAStartFailure` doc is updated.
- `crates/gridops-host-agent/src/client.rs`:
  - adds `ClientError::Rejected(String)`;
  - `send` becomes a thin wrapper over a new `exchange(request, settled)`. `settled` builds the error for an answer that sending again can't change but that carries no fleet error code: a 4xx other than 401 or 429 with no fleet error body, or a 2xx whose body doesn't parse;
  - `send` passes `ClientError::Unavailable`, so every existing route behaves exactly as before. `Client::bootstrap` passes `ClientError::Rejected`, so a body-less 403 is final for the fetch alone.
- `crates/gridops-host-agent/src/dispatch.rs`:
  - adds `pub enum Registration { Absent, Fetched(Bootstrap), Unavailable }`, which replaces `Option<Bootstrap>` in `dispatch_with`. The dispatcher can now tell "fetch failed" (`Unavailable`) from "never referenced, or refused" (`Absent`);
  - for a start with `Unavailable`, the runtime is still called without material (it refuses the start and removes what Prepare staged), and any `Failed` answer is replaced with `Failed { ControlPlane, retryable: true }`.
- `crates/gridops-host-agent/src/supervisor.rs`: adds the `Supervisor::registration` retry loop and the constants `MATERIAL_FIRST_BACKOFF` (1 s), `MATERIAL_MAX_BACKOFF` (4 s) and `ROOM_FOR_THE_START` (8 s).
  - The deadline is read from `command["deadline_at"]`, the envelope's own.
  - Only `ClientError::Unavailable` is retried: 5xx, 429, timeouts and connection errors. Any other error is final at once.
  - A retry happens only if the *next* fetch would still begin at least 8 s before the deadline. The check counts the back-off before that fetch.
  - Each retry is logged at INFO, and the final failure once at WARN. Both lines say "registration material".
  - Each fetch uses the credential the session holds at that moment.
- `docs/fleet-agent.md`: adds one paragraph under "When runners fail to start on a machine", on the retry, on the `control_plane` report and on the deploy order.
- `CHANGELOG.md`, Unreleased:
  - an **Upgrading** entry on the deploy order: server first; roll back agents first, then the server. This is the release-notes half of Acceptance 8;
  - a **Fixed** entry for the bug.

## Design decisions
- **The agent calls the runtime, then replaces its answer**, rather than answering `control_plane` without calling it.
  - Docker's `start()` removes the runner-tools and Playwright folders Prepare filled whenever a start fails (evidence.md).
  - The other way to clean up, `discard_environment`, is a no-op through the helper socket (`SocketHelper` doesn't forward it) and for Docker. Answering without the runtime would leak those folders on every control-plane failure.
  - The runtime refuses a start with no material before it touches anything, so calling it has no other effect. A `Succeeded` answer can't happen without material, and is kept as it is if it ever does.
- **A narrow client change, not a general one.** I considered making a body-less 4xx final in `send` for every route. That would change heartbeats (`resend_while_leased` resends only `Unavailable`) and runner output (`output.rs` retries `Unavailable` forever) for answers such as an axum extractor's plain-text 4xx or a proxy's 413. That is outside this issue, so only `bootstrap` opts in.
- **A 4xx on the fetch keeps today's answer.** The start goes to the runtime without material and is answered `configuration, false`. The issue says "keep a non-retryable code", and `configuration` is neither retried nor counted, as before. `Registration::Absent` covers both "no reference" and "refused", because they behave identically.
- **The deadline is not used to cap a fetch's own timeout.** If it were, a fetch the server holds past the deadline would end as `control_plane`. The existing test `recovery::host_recovers_when_its_agent_gets_a_start_too_late_to_run` pins `deadline` for exactly that case. A fetch that outlasts the deadline therefore still ends `deadline` (see Known issues).
- **`control_plane` is a separate constant, not a fourth entry in `NOT_THE_MACHINES_FAULT`.** Those three codes "would fail the same way anywhere" and are never retried. `control_plane` is not counted, but it is retried, and the separate constant keeps that difference visible.
- **The health rollups follow the gate.** `fleet_health::hour` and `health_live::start_failures_since` call `is_start_failure`, so they stop counting `control_plane` as a machine's start failure too. That matches what their docs say they count ("as the start gate … count them").

## Reuse / extend-vs-new
- The material fetch is extended in place in the supervisor's command loop. The back-off is its own small loop, not `resend_while_leased`:
  - `resend_while_leased` uses full jitter, a 30 s cap and a lease deadline with no room rule;
  - the brief asks for a fixed 1/2/4/4 s schedule against the command's deadline, keeping 8 s for the start;
  - reusing it would have meant parameterizing shared session code for one caller.
- The gate and retry classification is extended in `start_health.rs`, next to `is_start_failure`. `retry.rs` calls the new predicate.
- The client's `send` is extended through a parameterized `exchange`; no parallel HTTP path is added.

## Architecture notes for A
- **Protocol:** one new wire value, `FailureCode::ControlPlane` (`control_plane`).
  - An older server rejects it, so the server must ship first. This is in the CHANGELOG and docs. The PR body's deploy section is still O's to write: server first, and a rollback goes agents first, then the server.
  - There is no handshake gate, as the brief chose.
- **Public API changes in the host-agent crate:**
  - `Dispatcher::dispatch_with` now takes `Registration`, not `Option<Bootstrap>`. Its only caller is the supervisor;
  - `ClientError` gains the `Rejected` variant. Its only exhaustive-looking match is `output.rs`, which has a catch-all arm.
- **Core:** a new public fn, `start_health::is_retryable_start_failure`.
- No new dependencies, and no changes to schema, layering or dependency direction.

## Deviations from spec / wireframe
- The issue's Acceptance 2 says `dependency`; this implements `control_plane`, per the issue's own Fix (2), the brief and T's tests. `dependency` is counted by the gate, which Fix (3) forbids. T recorded the same resolution.
- No wireframe applies (no UI).

## Class sweep: every `failed(...)` site (brief: one row each)
"Kept" means the code and `retryable` flag are unchanged. Line numbers are as of this diff.

| Site | Cause | Before | After | Why |
|---|---|---|---|---|
| `supervisor.rs` `registration` (was `:478`, `.map_err(warn).ok()`) | `/bootstrap` fetch: 5xx, 429, timeout or connection error | one try, then the start went without material, giving `configuration, false` | retried 1/2/4/4 s while 8 s remain, then `control_plane, true` | Transient, and the cause is GridOps's API. Tested by AC1, AC2 and AC6. |
| same | `/bootstrap` 4xx (404/403/401, with or without a body) | `configuration, false` (a body-less 403 was `Unavailable` but not retried) | `configuration, false`, one fetch | Permanent: an unknown or expired reference, or auth. Tested by AC3. |
| `docker.rs:207` `start_runner` material missing | no material reached the runtime | `configuration, false` | kept in the runtime. The dispatcher replaces it with `control_plane, true` only when the fetch failed transiently. | The runtime can't know why. The dispatcher can. |
| `docker.rs:215`, `:244`; `native.rs:99`, `:103` | material present but unparsable, of an unknown kind, or a mode mismatch | `configuration, false` | kept | Permanent. AC4 guard. |
| `docker.rs:392`, `:397`, `:402` (GitLab material, mode or URL, socket not shared) | invalid material or profile | `configuration, false` | kept | Permanent (`docker_gitlab.rs` already covers this). |
| `docker.rs:137`; `native.rs:69` | request without an environment | `configuration, false` | kept | A malformed request. |
| `docker.rs:140`; `native.rs:72`, `:75`, `:176`; `docker.rs:1368`, `:1495`, `:1505`; `runtime.rs:56`; `helper.rs:211` (`NoRuntime`) | unsupported runtime kind, mode or operation | `unsupported, false` | kept | Permanent. |
| `docker.rs:145` | GitLab profile without the Docker socket | `configuration, false` | kept | Permanent profile configuration. |
| `docker.rs:152` `ensure_image`; `native.rs:81` release download | registry or GitHub unreachable or 5xx | `dependency, true` | kept | Already retryable. |
| `docker.rs:261`, `:405` | no socket configured on the agent | `permission, false` | kept | Operator configuration. |
| `docker.rs:299`, `:304`, `:428`, `:443`; `native.rs:86`, `:116`, `:168`; `docker.rs:1407`, `:1420`, `:1464`, `:1499`, `:2595` | `docker` or process failure, a busy daemon, IO | `runtime, true` | kept | Already retryable. |
| `docker.rs:438` GitLab `Exited(77)` | GitLab answered 403 to verify | `configuration, false` + `registration_refused` | kept | Permanent. GitLab being unreachable is exit 69, which is already `runtime, true`. |
| `docker.rs:1395`, `:1405`; `native.rs:149` | runner exited or missing (inspect) | `resource_unavailable, false` | kept | A fact about the runner, not a failure to retry. |
| `docker.rs:508/510` (`add_package_cache`), `:2153` (`image inspect`), `:2001`, `:2010` (`externals_cache`), `fill_externals_cache` / `fill_staging` (`:2215`-`:2352`) | the `Refusal::runtime` vs `::configuration` split | already split by cause: Docker and IO errors are `runtime, true`; missing, unwritable or invalid content is `configuration, false` | kept | Already classified by cause. |
| `docker.rs:2159`, `:2166` `shared_runner` creating the work folder or runner root | `create_dir_all` failing after the PermissionDenied move-aside (a missing parent, a read-only filesystem, a file in the way, a full disk) | `configuration, false` | kept, **flagged** | Nearly every remaining cause is permanent host setup. A full disk could pass, but it is the machine's own fault and none of the issue's transient classes (server or registry 5xx, network, timeout, busy daemon). `runtime, true` would start counting these against the gate. Left for a follow-up if wanted. |
| `docker.rs:2577` `started` | Docker returned an ID `UpstreamText` rejects | `runtime, false` | kept | Not transient: the same ID comes back again. |
| `helper.rs:306` socket | an unparsable request on the helper socket | `configuration, false` | kept | Permanent. |
| `helper.rs:335` socket `unavailable()` | helper unreachable or timed out | `dependency, true` | kept | Already retryable. |
| `dispatch.rs:137` `refused(Deadline)` (T's flagged candidate) | the command arrived past its deadline: a slow server, a queue behind this agent's own long command, or a fetch that outlasted the deadline | `deadline, false`, counted, retried | kept | The agent can't tell the server's slowness from its own queue. The fetch-outlasted case is pinned to `deadline` by the existing `recovery::host_recovers_when_its_agent_gets_a_start_too_late_to_run`. The server already retries it (`is_start_failure` is true), so the only cost is the gate count. See Known issues. |
| `dispatch.rs` `refused(Permission)` (unowned environment or resource, `remains`), `refused(Configuration)` (a prepare already owned), `refused(Unsupported)` | a fenced or stale command | `false` | kept | Permanent by design: a safety refusal. |
| `dispatch.rs` `cut_short()` | interrupted before it took effect | `cancelled, true` | kept | Already retryable. |

**Sites changed:** one, the fetch. Its transient case is tested by AC1, AC2 and AC6, so T has no further transient-case test to add.

## Gate-input verdicts (brief: the five other counted inputs)
| Input | Where it's recorded | Does recorded evidence show a server cause? | Verdict |
|---|---|---|---|
| `AgentSessionLost` (`reconnected`, `ended`, `replaced`) | `registry/commands.rs` `settle_unreceived`, `undeliverable_cause` | No. The detail has `session`, `delivered`, `attempts`, `elapsed_ms` and `allowed_ms`. Nothing records that a session ended because the API answered 5xx: the server records none of its own 5xx answers, and the agent's reconnect reason isn't sent. | Keep counting (today's behaviour). |
| `HostEpochChanged` | `undeliverable_cause` | No. Re-enrolment or recovery is an operator or machine event. | Keep. |
| `StartDeadlineExpired` | `undeliverable_cause` (undelivered past its deadline) | No. The detail carries timing but not why delivery failed: an offline agent, or a server too slow to hand it out. | Keep. |
| `PrepareDeadlineExpired` (undelivered, and delivered with no answer) | `undeliverable_cause` | No. In "delivered but the agent did not answer", the server cannot see whether the agent's result post was answered 5xx. The agent journals and redelivers the result on its next session (`deliver_results`), but by then the failure is recorded. | Keep. |
| `AgentOutcomeUnknown` (the four uncertain codes) | `agent_reported` with `Uncertain` | No. The agent's own uncertainty about local state. | Keep. |

T's guard `the_gates_other_inputs_still_count_as_recorded_today` pins all of these and passes. No input changed, so there is no AC7 server-caused/machine-caused pair to add beyond `control_plane`'s.

## Tier 1 self-check (incl. tests now GREEN)
Every command ran under the run's build env and process guard (`build-env.mjs env … 339` + `process-guard.mjs run`).

```
$ cargo fmt --all -- --check
FMT-OK            (production files only; cargo fmt changed no test file: git status lists only the six production .rs files)

$ cargo clippy --workspace --all-targets --locked --keep-going -- -D warnings -A clippy::unused_async_trait_impl
  --> crates/gridops-api/tests/fleet_http/bootstrap_retry.rs:1:66            doc_markdown
  --> crates/gridops-core/tests/fleet_start_gate_cause.rs:4:53               doc_markdown
  --> crates/gridops-core/tests/fleet_start_gate_cause.rs:185:5              items_after_statements
  --> crates/gridops-host-agent/tests/docker_runtime.rs:751:23, 754:13       doc_markdown
  (no finding in production code; all five are in T's new test code, see "Tests that look wrong")

$ cargo test --locked -p gridops-core --test fleet_start_gate_cause
test control_plane_is_a_failure_code_on_the_wire ... ok
test the_control_planes_failures_never_close_a_machines_start_gate ... ok
test the_gates_other_inputs_still_count_as_recorded_today ... ok
test result: ok. 3 passed; 0 failed

$ cargo test --locked -p gridops-host-agent --test docker_runtime
test material_that_arrived_but_is_invalid_is_still_a_configuration_failure ... ok
test result: ok. 5 passed; 0 failed

$ cargo test --locked -p gridops-api --test fleet_http bootstrap_retry
test bootstrap_retry::a_bootstrap_fetch_refused_with_a_4xx_is_not_retried ... ok
test bootstrap_retry::a_bootstrap_fetch_answered_503_twice_then_the_material_starts_the_runner ... ok
test bootstrap_retry::three_bootstrap_outages_on_one_machine_leave_its_start_gate_open_and_each_start_is_retried ... ok
test bootstrap_retry::a_bootstrap_fetch_failing_until_the_deadline_fails_the_start_as_control_plane_and_is_retried ... ok
test result: ok. 4 passed; 0 failed; 170 filtered out; finished in 13.41s
```

Full workspace, on the final tree:
```
$ cargo test --workspace --locked --no-fail-fast
52 test binaries: passed=1593 failed=0 ignored=8        EXIT=0
  fleet_http: test result: ok. 174 passed; 0 failed      (incl. the 4 bootstrap_retry tests)
  recovery::host_recovers_when_its_agent_gets_a_start_too_late_to_run ... ok   (a fetch held past the deadline still answers `deadline`)
```
An earlier fail-fast workspace run hit one failure:
- the test: `gridops-api` bin `fleet::health::tests::concurrent_misses_on_every_window_share_one_live_reading` (`live_calls` 3, expected 1);
- why it is unrelated: it is a 200 ms coalescing-timing test of the health page's live reading, and touches no code changed here;
- it passed 3 of 3 alone, and in the full rerun above.

## Evidence appendix
`docs/handoffs/0339-bootstrap-retry/evidence.md`

## Tests that look wrong (for T)
- **Clippy, as CI runs it, fails on T's new test code.** No behaviour is wrong; this is format only. With `-D warnings`:
  - `crates/gridops-core/tests/fleet_start_gate_cause.rs:4`: `doc_markdown`. Write `` `GridOps` ``.
  - `crates/gridops-core/tests/fleet_start_gate_cause.rs:185`: `items_after_statements`. Move `use PlacementFailureReason as R;` to the top of the function.
  - `crates/gridops-api/tests/fleet_http/bootstrap_retry.rs:1`: `doc_markdown` (`GridOps`).
  - `crates/gridops-host-agent/tests/docker_runtime.rs:751` and `:754`: `doc_markdown` (`GridOps`, in the new test's doc comment).
- I did not edit these, because F never edits tests. CI's clippy step stays red until T fixes them.

## Known issues
- **A fetch that hangs until the client's 30 s timeout is not retried in time.** It outlasts a 30 s start deadline, and the start is answered `deadline` (counted by the gate and retried by the server), exactly as today. Capping each fetch at the deadline would turn the existing `recovery::host_recovers_when_its_agent_gets_a_start_too_late_to_run` from `deadline` into `control_plane`. That is T's and the brief's call, not mine. Timeouts and connection errors that end with 8 s or more left are retried like a 503.
- **`dispatch.rs:137` `refused(Deadline)` keeps counting.** See the sweep table. A follow-up could have the agent report `control_plane` when the command arrived in time and only the server's slow `/bootstrap` made it late. That would change the pinned recovery test above.
- **`shared_runner` folder creation** (`docker.rs:2159`, `:2166`) stays `configuration, false`, flagged in the sweep table.
- **The PR body's deploy section** (Acceptance 8) is for O or S to write: server first, and a rollback goes agents first, then the server. The CHANGELOG Upgrading entry and the docs paragraph already say so.

## Files changed
- `crates/gridops-core/src/fleet/protocol/outcomes.rs`
- `crates/gridops-core/src/fleet/start_health.rs`
- `crates/gridops-core/src/fleet/retry.rs`
- `crates/gridops-host-agent/src/client.rs`
- `crates/gridops-host-agent/src/dispatch.rs`
- `crates/gridops-host-agent/src/supervisor.rs`
- `docs/fleet-agent.md`
- `CHANGELOG.md`
