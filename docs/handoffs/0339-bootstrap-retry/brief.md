# Brief: #339 retry the registration-material fetch and report a transient failure as retryable

Title (Conventional Commit): fix(host-agent): retry the registration-material fetch and report a transient failure as retryable

Issue: #339 (its Problem, Fix and Acceptance are the spec; read them first).

## Where

- `crates/gridops-host-agent/src/supervisor.rs` (~line 478): the bootstrap fetch, currently `.map_err(warn).ok()`.
- `crates/gridops-host-agent/src/docker.rs` (~195-244, 391-405, and every other `failed(FailureCode::_, false)`): how a missing or invalid material is answered.
- `crates/gridops-core/src/fleet/protocol/outcomes.rs` (`FailureCode`): add `ControlPlane` (wire `control_plane`) for a failure caused by GridOps's own API (the registration-material fetch failing with 5xx, a timeout or a connection error). That is the one protocol addition.
- `crates/gridops-core/src/fleet/start_health.rs` and `retry.rs`: `control_plane` is retried by `retry_failed_start` and is never counted by the start gate (`is_start_failure` is false for it, but the retry still happens; if those two are coupled today, decouple them). Then sweep the gate's other counted inputs (`AgentSessionLost`, `PrepareDeadlineExpired`, `StartDeadlineExpired`, `HostEpochChanged`, `AgentOutcomeUnknown`) for causes on the server's side: a session the API ended with a 5xx, or a deadline that passed while the agent's result post was answered 5xx. Where the recorded evidence can tell the server caused it, it must not count. Where nothing recorded can tell, say so in the verdict table and keep today's behaviour; don't guess.

## Rules

- Deploy order: server first. The PR body's deploy section says the server ships before any agent that can send `control_plane`, and that a rollback goes agents first, then server.

- Retry back-off: start at 1 s, double up to 4 s, and stop when less than 8 s of the start command's deadline remain. The deadline is in the command envelope; use it, don't hard-code 30 s. Log each retry at `info`, and the final failure once at `warn`.
- Retry only 5xx, timeouts and connection errors. A 4xx is final at once.
- Acceptance 6 and 7 in the issue are required tests: three `/bootstrap` 503s on one machine leave its start gate open and each start is retried; each changed gate input has a server-caused case (gate open) and a machine-caused case (gate closes).
- The class sweep in the issue is required. Record each `failed(...)` site in handoff-F as one row: site, cause, before, after, why. A site whose cause can only be permanent keeps its code. Each changed site gets a test of its transient case.
- The repo is public: no private host, tailnet or account names in code, docs, tests or commit text. Use "a machine", not host names.
- Rust format, clippy (as CI runs it) and the full workspace tests green.
- `docs/fleet-agent.md`: one short paragraph on the retry, and on how a failed fetch is reported.
