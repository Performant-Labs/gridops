# Decision journal: #339 Retry the registration-material fetch and report a transient failure as retryable

## Phase 4 Tester (T, RED) - 2026-12-11T17:41:53+00:00
- **Decided:** RED is valid (docs/handoffs/0339-bootstrap-retry/handoff-T-red.md).
  - **Four fleet_http tests** in a new `crates/gridops-api/tests/fleet_http/bootstrap_retry.rs`, with the real agent and API behind the recovery proxy:
    - AC1: 503 twice, then the material;
    - AC2: 503 until the deadline, giving `control_plane`, the back-off and stop rule, the logs, and the server's retry;
    - AC3: a 4xx is final (guard);
    - AC6: three outages on one machine leave its gate open, and all three starts are retried and placed back on it.
  - **Three core tests** in a new `crates/gridops-core/tests/fleet_start_gate_cause.rs`:
    - the wire code;
    - the AC7 pair for `control_plane`;
    - a guard that the five other gate inputs, as recorded today, still count.
  - **One Docker guard** for AC4 in `crates/gridops-host-agent/tests/docker_runtime.rs`.
  - The contract:
    - `FailureCode::ControlPlane` (`"control_plane"`), produced above the runtime;
    - a 1/2/4/4 s back-off, with no fetch begun with less than 8 s to the envelope's deadline;
    - a 4xx final, including one with no body;
    - INFO per retry and one WARN;
    - the gate excludes `control_plane` while `retry_failed_start` still retries it.
- **Assumed:**
  - The brief's `control_plane` wins over the issue's Acceptance 2 wording (`dependency`). The issue's own Fix says `control_plane`, and `dependency` counts in the gate.
  - With no `handoff-A.md` or `a --` commit for #339, the driver's dispatch after the brief commit stands for the plan's approval.
  - "Stop when less than 8 s of the deadline remain" means no fetch begins with less than 8 s left. The check must count the back-off that comes before that fetch, so the start itself keeps its room.
  - For the five other gate inputs, nothing in their recorded detail tells the server's fault from the machine's, so today's shapes keep counting. The server records none of its own 5xx answers.
- **Hedged:**
  - AC5 (the class sweep) is pinned only at the fetch site. F's verdict table decides the other sites, and T adds a transient-case test at Phase 6 for each further site F changes. The candidate flagged is `dispatch.rs:109` `refused(Deadline)`.
  - If F finds recorded evidence for one of the five other inputs, the guard would need a server-caused/machine-caused pair instead. That is for T at Phase 6.
  - A dispatcher that skips the runtime leaves the Prepare-filled runner-tools and Playwright folders behind, which Docker's failed `start()` removes. This is left to F: override the runtime's answer, or extend `discard_environment`.
  - The log assertions install one global `tracing` subscriber in the `fleet_http` binary, with per-thread capture. A per-test `set_default` lost every event when tests ran in parallel.
- **Evidence:**
  - Read: the issue, the brief, `supervisor.rs` (the command loop and `resend_while_leased`), `client.rs`, `dispatch.rs`, `helper.rs`, `docker.rs` (the prepare/start/inspect/cleanup failure sites and `Refusal`), `start_health.rs`, `retry.rs`, `failure.rs`, and `registry/commands.rs` (`agent_reported`, `settle_unreceived`, `undeliverable_cause`, `cancel_undeliverable`, `claim_bootstrap`).
  - Read the fleet_http harness: `placement.rs`, `recovery.rs` (`Proxy`/`Faults`), `start_retry.rs` and `busy_database.rs`.
  - Ran in the worktree: compile RED in core (2 errors, both the missing `ControlPlane`). In fleet_http, 3 tests fail on their own feature assertions and the 4xx guard passes. The Docker guard passes.
  - Stub in a `/tmp` scratch copy, since deleted:
    - the suite passes, 3 runs in a row;
    - the full `fleet_http` passes, 174 of 174, and so do `gridops-core` and `gridops-host-agent`;
    - mutations M1, M3, M4 and M7 were each caught.
  - The shared target dir was `cargo clean -p`'d before the worktree RED was taken.

## Phase 6 Feature Implementor (F) - 2026-12-11
- **Decided:** implementation done (docs/handoffs/0339-bootstrap-retry/handoff-F.md).
  - Core:
    - `FailureCode::ControlPlane` (`control_plane`);
    - `start_health::is_start_failure` no longer counts it;
    - a new `is_retryable_start_failure`, which `retry_failed_start` uses, still retries it.
  - Agent:
    - `Supervisor::registration` fetches again after 1 s, 2 s, then every 4 s on `ClientError::Unavailable` only, while the next fetch would begin at least 8 s before the envelope's `deadline_at`. INFO per retry, one WARN at the end;
    - `dispatch::Registration { Absent, Fetched, Unavailable }` replaces `Option<Bootstrap>`;
    - a start with `Unavailable` still goes to the runtime without material, so Docker removes the Prepare-staged folders (also through the helper socket), and any `Failed` answer becomes `control_plane, true`.
  - Client: `exchange(request, settled)` under `send`. Only `bootstrap` reads a body-less 4xx as final (`ClientError::Rejected`); every other route is unchanged.
  - Class sweep: one site changed, the fetch. The five other gate inputs keep counting, because nothing recorded tells a server cause.
  - Docs paragraph, plus CHANGELOG Fixed and Upgrading (server first) entries.
- **Assumed:**
  - "Retry timeouts" is satisfied by retrying a timeout that ends with room left. A fetch's own timeout is not capped at the deadline, since the existing recovery test pins `deadline` for a fetch the server holds past it.
  - CHANGELOG entries are expected of a fix PR (recent fix PRs add them), and they are the "release notes" of Acceptance 8.
- **Hedged:**
  - `dispatch.rs:137` `refused(Deadline)` and `shared_runner`'s folder-creation `configuration` are kept and flagged as follow-ups in the sweep table, not changed.
  - Clippy (`-D warnings`) fails on five doc and lint findings in T's new test files. They are flagged for T, not edited.
  - `fleet::health::tests::concurrent_misses_on_every_window_share_one_live_reading` failed once in the parallel workspace run. It passed 3 of 3 alone. It is timing-based and unrelated.
- **Evidence:** read `supervisor.rs`, `client.rs`, `dispatch.rs`, `helper.rs`, `runtime.rs`, `docker.rs` (every `failed`/`Refusal` site), `native.rs`, `activity.rs`, `start_health.rs`, `retry.rs`, `registry/commands.rs`, `outcomes.rs`, the fleet_http harness and T's tests. Ran fmt and clippy, then T's 8 tests (GREEN) and the workspace suite (see handoff-F.md). Source facts are in evidence.md.

## T (Phase 7, GREEN)

- **Decided:** repaired the five clippy findings in my own new test files (doc backticks, hoisted `use`) rather than leave CI red; touched no production code. Verdict PASS.
- **Assumed:** the `concurrent_misses_on_every_window_share_one_live_reading` failure in the loaded workspace run is a pre-existing timing flake; it passed 3 of 3 alone and touches no changed code.
- **Hedged:** none beyond F's flagged follow-ups.
- **Evidence:** fmt and clippy (`-D warnings`) clean; workspace 1592 passed, 1 flake; mutation (drop `CONTROL_PLANE` from the gate exclusion) failed two authored tests, then reverted.

## A (Phase 7, anti-duplication gate)

- **Decided:** PASS. F extended the supervisor's fetch, `start_health.rs` and the client's `send` (through `exchange`) in place. The only new loop, a fixed 1/2/4/4 s back-off, differs from `resend_while_leased` (jitter, 30 s cap, lease deadline) and F justified it.
- **Assumed:** the brief's "Where" section serves as the Reuse map; no separate survey map was provided.
- **Hedged:** three `warn` findings (the second back-off loop, the separate `CONTROL_PLANE` constant and predicate, the `Rejected` variant). Each is a deliberate, documented divergence.
- **Evidence:** diff 3d7cca4..42c1952 of core and host-agent sources; grep of every `is_start_failure` caller and every code list; handoff-F reuse section and sweep.

## A (Phase 7, anti-duplication gate, round 2)

- **Decided:** PASS again. The only change since the round-1 PASS (42c1952) is T's test-only deletion of one duplicate test in `fleet_start_gate_cause.rs`; no `src/` file changed, so there is no new drift or parallel path.
- **Assumed:** the brief's "Where" section still serves as the Reuse map.
- **Hedged:** the same three `warn` findings (second back-off loop, separate `CONTROL_PLANE` constant and predicate, `Rejected` variant), each a deliberate, documented divergence.
- **Evidence:** `git diff 42c1952 HEAD` lists no file under `crates/*/src`; the test file's remaining imports are all used.
