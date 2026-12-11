# Handoff-T-red: Phase 4 - Retry the registration-material fetch and report a transient failure as retryable (#339)

**Date:** 2026-12-11
**Branch:** fix/339-bootstrap-retry (head 2610d73; no production code yet)
**Brief / wireframe reviewed:** `docs/handoffs/0339-bootstrap-retry/brief.md`, and issue #339 (Problem, Fix, Acceptance). Wireframe: N/A (no UI).

## A precondition
The run directory has no `handoff-A.md`, and there is no `a --` commit for #339. The driver sent this phase straight after the brief commit (2610d73), so A's plan review either ran without a commit or does not run at this rigor. I took the brief as the approved plan. If A should have run, this RED stands as written, and A can review it with the plan.

**Spec conflict, resolved in favour of the brief.** The issue's Acceptance 2 says the start "fails `dependency` with `retryable=true`". The issue's own Fix (2) and the brief both say the new code `control_plane`, and `dependency` is counted by the start gate (`start_health.rs:232`), which is what Fix (3) forbids. The tests pin `control_plane`.

## Contract the tests fix (F must provide these)
In Rust, a RED over a new item starts as a compile RED, as on #335, #327 and #304.

- **Wire:** `gridops_core::fleet::protocol::outcomes::FailureCode::ControlPlane`, serialized `"control_plane"`. This is the brief's one protocol addition.
- **What the agent answers** for a start whose `/bootstrap` fetch failed transiently is `Failed { code: ControlPlane, retryable: true }`. The server records it as `agent_reported` with `agent_code: "control_plane"` and `retryable: true`.
  - That answer cannot depend on the runtime. The fleet_http stand-in runtime (`FakeDocker`) still answers `configuration` to a start it is given with no material, as Docker does (`docker.rs:207`).
  - So the dispatcher, which the issue says must tell "fetch failed" from "never referenced", produces `control_plane` above the runtime.
  - F may still call the runtime for its failed-start cleanup, if the final answer is overridden. See the notes below.
- **Retry schedule, measured at the proxy:**
  - back-off of 1 s, 2 s, 4 s, 4 s, …, with no jitter. The tests allow -10 % to +1 s;
  - retried only on 5xx, a timeout or a connection error;
  - **no fetch begins with less than 8 s left before the envelope's `deadline_at`** (+0.5 s slack). The stop check must count the back-off that comes before the next fetch;
  - the agent must not give up while another fetch would still have 8 s of room.
- **A 4xx is final at once.** That includes a 4xx with no JSON body: today `client::send` turns a body-less 403 into `ClientError::Unavailable("403 Forbidden")` (client.rs, the `_ => Unavailable(status)` arm). The result is non-retryable and never `control_plane`.
- **Logs** come from the agent's `gridops_host_agent` targets:
  - each retry is one INFO line, and the final failure is exactly one WARN line;
  - both lines contain the word "registration" (case-insensitive), as in today's "registration material unavailable".
- **Server:**
  - `start_health::start_gate` never counts an `agent_reported` failure whose `agent_code` is `control_plane`;
  - `retry::retry_failed_start` still retries it. Today both go through `is_start_failure`, so they must be decoupled, as the brief says.
  - The five other gate inputs keep counting, as they are recorded today.

## Tests authored

| Test | AC / behaviour | Tier, and why |
|---|---|---|
| `fleet_http::bootstrap_retry::a_bootstrap_fetch_answered_503_twice_then_the_material_starts_the_runner` | **AC1**: the proxy answers `/bootstrap` 503 twice. The fetch statuses are exactly `[503, 503, 200]`, with gaps of at least 1 s and then 2 s. The placement runs and no `placement_failed` is recorded. The runtime got the material once, and the start command `succeeded`. | Integration: the real agent and API, with the recovery proxy. The retry lives in the supervisor's command loop, which only a real session reaches. |
| `fleet_http::bootstrap_retry::a_bootstrap_fetch_failing_until_the_deadline_fails_the_start_as_control_plane_and_is_retried` | **AC2** and the brief's back-off rules, on a 21 s start with 503 every time:<br>- at least 5 fetches, at gaps of about 1, 2, 4 and 4 s;<br>- none begins with less than 8 s left, and no early give-up;<br>- the start command ends `failed` (answered before its deadline), with `agent_code` `control_plane` and `retryable` true;<br>- INFO lines are at least the number of retries, and there is exactly 1 WARN;<br>- `retry_failed_start` answers `Retried`, attempt 2. | Integration. Timing and the server's retry are only observable end to end. It takes about 13 s. |
| `fleet_http::bootstrap_retry::a_bootstrap_fetch_refused_with_a_4xx_is_not_retried` | **AC3**, two cases:<br>- a body-less 403 from the proxy;<br>- a real 404 from the API (the material is erased while the proxy holds the fetch).<br>Each case fetches exactly once, and the failure is `retryable: false`, not `control_plane`. | Integration. **Guard:** green today, and it fails an implementation that retries 4xx. See mutation M1. |
| `fleet_http::bootstrap_retry::three_bootstrap_outages_on_one_machine_leave_its_start_gate_open_and_each_start_is_retried` | **AC6**: three starts on one machine (10 s deadline each, 503 throughout) each fail as `control_plane`, retryable. The machine's `startGate` is null. Each placement is `Retried`. After healing, admission places all three replacements on that machine, the only one there is. | Integration. "Gate open" is shown by admission itself, not only by the read. |
| `gridops-core/tests/fleet_start_gate_cause.rs::control_plane_is_a_failure_code_on_the_wire` | Wire: `FailureCode::ControlPlane` is the string `"control_plane"`, both ways. | Unit. |
| `…::the_control_planes_failures_never_close_a_machines_start_gate` | **AC7** for the input #339 changes. One to six `agent_reported`/`control_plane` events leave `start_gate` `None`. Three `dependency` events close another machine's gate. Mixed: two machine failures plus six control-plane failures stay open, and a third machine failure closes the gate with 3 counted. | Integration on core's seeded SQLite, with no HTTP. It goes through `start_gate`, so it holds whatever `is_start_failure`'s signature becomes. |
| `…::the_gates_other_inputs_still_count_as_recorded_today` | Brief: "Where nothing recorded can tell, … keep today's behaviour". Eleven detail shapes, each exactly as `registry/commands.rs` writes it today:<br>- `agent_session_lost`, with `reconnected`, `ended` and `replaced`;<br>- `host_epoch_changed`;<br>- `start_deadline_expired`;<br>- `prepare_deadline_expired`, undelivered and delivered;<br>- `agent_outcome_unknown` × 4 uncertain codes.<br>Three of each still close the gate. | Same tier. **Guard:** green today, and fails a sweep that stops counting an input without recorded evidence. |
| `gridops-host-agent/tests/docker_runtime.rs::material_that_arrived_but_is_invalid_is_still_a_configuration_failure` | **AC4**: material that is not JSON, of an unknown kind, or a persistent runner's registration for an ephemeral runner is `Configuration`, `retryable: false`, and creates no container. | Integration with the stand-in `docker`: the material check is in `DockerRuntime`. **Guard:** green today. GitLab's equivalents are already covered by `docker_gitlab.rs::a_gitlab_start_with_unusable_material_creates_nothing`. |

**Support changes (test code only):**
- `fleet_http.rs` registers the new module.
- `FakeDocker::bootstraps` (`placement.rs`) and `Faults::hold_bootstrap` (`recovery.rs`) become `pub(super)`.

**The log capture.** `bootstrap_retry.rs` installs one global `tracing` subscriber in the `fleet_http` binary, through `set_global_default` and not `try_init`, so the `log` crate's logger stays unclaimed. It writes each line to the capture of the thread that logged it. Other tests' lines are discarded.

A per-test `set_default` was tried first. It lost every event when the four tests ran together: other threads register the agent's callsites with no subscriber interested. It captured fine alone. The global form passed 3 runs in a row in parallel.

**Deliberately not tested here:**
- **AC5** (the class sweep) for any site other than the fetch. Which sites change is F's verdict table.
  - My read of `docker.rs`, `native.rs`, `helper.rs` and `dispatch.rs` finds them already split by cause: `Refusal::runtime` vs `::configuration`, and `ensure_image` → `Dependency, true`.
  - The one candidate I would flag is `dispatch.rs:109` `refused(FailureCode::Deadline)`, which is non-retryable and counted by the gate. A start that arrives late because the server was slow, including a fetch that outlasted the deadline, is answered that way.
  - For each further site F changes, F names it in handoff-F, and T adds its transient-case test at Phase 6.
- **AC7** for the five other inputs, beyond the guard above. If F's verdict table finds *recorded* evidence for one, F names the field, and T adds the server-caused/machine-caused pair at Phase 6.
- **AC8** and the docs: the deploy-order section of the PR body and `docs/fleet-agent.md` (S).
- Timeouts and connection errors as retry triggers. The proxy can inject statuses only, so the retry trigger is pinned with 503 alone.

## RED confirmation
Every run used the run's build env and process guard: rustc 1.98.1, and `CARGO_TARGET_DIR=/home/deploy/.cache/cargo-target-wt-0339-3b3a3c17b572`.

**1. Worktree (the real state), after `cargo clean -p` of every workspace crate**

Compile RED in core, from the missing variant only:
```
$ cargo test -p gridops-core --test fleet_start_gate_cause
error[E0599]: no variant, associated function, or constant named `ControlPlane` found for enum `FailureCode` in the current scope
  --> crates/gridops-core/tests/fleet_start_gate_cause.rs:92:43
error[E0599]: … `ControlPlane` … --> crates/gridops-core/tests/fleet_start_gate_cause.rs:97:22
error: could not compile `gridops-core` (test "fleet_start_gate_cause") due to 2 previous errors
```
Runtime RED in fleet_http, each test failing on its own feature assertion:
```
$ cargo test -p gridops-api --test fleet_http bootstrap_retry
a_bootstrap_fetch_answered_503_twice_then_the_material_starts_the_runner  FAILED
  the start must run once the material comes through: [{"agent_code":"configuration",…,"retryable":false}]  left: "failed" right: "running"
a_bootstrap_fetch_failing_until_the_deadline_fails_the_start_as_control_plane_and_is_retried  FAILED
  with 21 s allowed the agent must fetch 5 times (0, 1, 3, 7, 11 s), not 1: gaps []
three_bootstrap_outages_on_one_machine_leave_its_start_gate_open_and_each_start_is_retried  FAILED
  left: String("configuration") right: "control_plane"
a_bootstrap_fetch_refused_with_a_4xx_is_not_retried  ok   (guard)
test result: FAILED. 1 passed; 3 failed
$ cargo test -p gridops-host-agent --test docker_runtime
material_that_arrived_but_is_invalid_is_still_a_configuration_failure ... ok   (guard); 5 passed
```
Behind the compile RED, `the_control_planes_failures_never_close_a_machines_start_gate` fails against today's code. `is_start_failure(AgentReported, Some("control_plane"))` is `true`, because the code is not in `NOT_THE_MACHINES_FAULT` (`start_health.rs:37`), so three events close the gate where the test asserts `None`. `the_gates_other_inputs_still_count_as_recorded_today` is a guard and green today.

The format check (`rustfmt --edition 2024 --check`) is clean on every changed test file. `cargo clippy -p gridops-api --test fleet_http -p gridops-host-agent --test docker_runtime -- -D warnings` reports nothing in them.

**2. The suite can be satisfied, shown with a minimal stub in a scratch copy under `/tmp`**

The copy was never in the worktree and never staged, and is now deleted. It shared the run's target dir, which the build-env hook requires, so every workspace crate was `cargo clean -p`'d afterwards and the RED above was taken after that.

The stub, about 60 lines:
- adds `ControlPlane`;
- adds `"control_plane"` to `NOT_THE_MACHINES_FAULT`, and lets `retry.rs` pass `control_plane` past the `is_start_failure` refusal;
- gives the client a `Rejected(u16)` for a body-less 4xx;
- adds the supervisor's retry loop: deadline from `command["deadline_at"]`, retry on `Unavailable` while `deadline − now − delay ≥ 8 s`, INFO per retry, one WARN;
- adds a `fetch_failed` flag through `dispatch_with`. For a start, `execute` answers `Failed{ControlPlane, true}` before the runtime is called.

Results against the stub:
- all 4 fleet_http tests and all 3 core tests pass, 3 runs in a row;
- the **whole** `fleet_http` binary passes, 174 of 174, and so do `gridops-core` and `gridops-host-agent`. The contract conflicts with no existing test.

**Mutations of the stub, each caught:**

| Mutation | Caught by |
|---|---|
| M1: a body-less 4xx is treated as unavailable (today's client) | the 4xx test: `left: [403, 403, 403, 403, 403, 403, 403] right: [403]` |
| M3: the stop check ignores the coming back-off | AC2: "a fetch began 5528 ms before the deadline; none may begin with less than 8 s left" |
| M4: control_plane is excluded from the gate but the retry is not decoupled | AC2 and AC6, which both fail on the retry |
| M7: each retry is logged at WARN | AC2: "each retry of the fetch is logged at INFO: []" |
| Today's code (no stub) | AC1, AC2 and AC6, as in section 1 |

By reading the assertions, these are also caught, though I did not run them:
- no 4 s cap: only 4 fetches fit in 21 s;
- giving up after one retry: the "stopped retrying while another fetch still had 8 s of room" assertion;
- reporting `dependency`: the `agent_code` assertion;
- counting `control_plane` in the gate: AC6's `startGate` and the core test.

## Notes for F
- **The leftover folders after a start the runtime never saw.** Docker's `start()` removes the runner-tools and Playwright folders after a failed start (`docker.rs:184-190`, which calls `remove_runner_tools_after_failed_start` and `remove_playwright_folder_after_failed_start`). Those folders were filled at Prepare. If the dispatcher answers `control_plane` without calling the runtime, nothing removes them. Either call the runtime and override its answer, or have `DockerRuntime::discard_environment` remove them. The tests allow either.
- **The deadline is in the command JSON** (`command["deadline_at"]`, a `WireTimestamp`). The tests read the same value from `host_commands.deadline_at`.
- **`host_recovers_when_its_agent_gets_a_start_too_late_to_run`** (recovery.rs) still expects `deadline` for material that arrives after the deadline. The stub kept it green: a fetch that succeeds late is unchanged.
- **Clippy:** CI runs `cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl`.
- **The repo is public.** The new core test picks seeded machines by index (`fleet.hosts[0]`, `[1]`), not by the fixture's names.

## Ready for F
RED is valid:
- **compile RED in core:** the only errors are the 2 uses of the missing `FailureCode::ControlPlane`;
- **runtime RED in fleet_http:** AC1, AC2 and AC6 each fail on their own feature assertion;
- **three guards stay green** (AC3, AC4, the five other gate inputs), as "as today" requires;
- **satisfiable:** a minimal implementation passes the whole suite, and every mutation run was caught.

F may implement against these tests.
