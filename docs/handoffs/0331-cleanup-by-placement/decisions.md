# Decision journal: #331 Clean an uncertain placement whose start was never confirmed, by placement

## Phase 3 Architecture (A, up-front plan review) - 2026-12-11T06:49:15+00:00
- **Decided:** PASS, with no block findings and 7 warn findings, 4 of them rulings (docs/handoffs/0331-cleanup-by-placement/handoff-A.md).
  - (1) The command is a new placement-scoped variant, `AgentOperation::CleanupPlacement`, whose database kind stays `"cleanup"`. This follows the `InspectHost`/`Inspect` precedent. `host_commands.kind` has a CHECK constraint, and `apply_to_placement` settles on `"cleanup"`. `Cleanup { expected_resource }` is unchanged, the stale-epoch exemption covers the new variant, and the helper only ever sees the old `Cleanup`.
  - (2) `Cleaned.local_identity` and both claims' `resource` become optional, skipped when absent, so existing results are byte-identical. No identity is fabricated. `evidence_matches` gets an arm for the placement form, and one constructor (the generalised `docker::cleaned`) builds the evidence.
  - (3) The capability is a `HandshakeRequest` bool shaped like `results_flushed`, stored in a new `fleet_hosts` column (migration `0057_`). Every new session writes it. `issue_command` checks it inside its IMMEDIATE transaction, with a new `IssueRefusal`. `finish` pre-checks it silently, so an older agent behaves as it does today. The server ships first.
  - (4) Resolution happens in `Dispatcher`, from the `environments` row and the live runtime only. It reuses the per-runtime lookup behind `interrupted_start`: one lookup per runtime, waiting no longer than the cleanup's deadline. `rebooted` comes from the boot in which the start was received.
  - (5) Tart's answer is `HostRuntime`'s existing Unsupported routing, so `gridops-tart-agent` does not change. In socket-helper mode, the "environment, no identity" case stays uncertain.
  - (6) Update the user-facing statements of the old "repair only" rule: two docs, the health detail, the UI waiting reason and three code docs. Document the journal precondition of the "no environment = absence" ruling.
  - (7) The PR body carries #328's tables, and the schema tests' column lists are updated.
- **Assumed:**
  - With no `survey.md`, the brief's Design, the operator rulings and the #328 PR body are the Reuse map.
  - The brief's spec text is issue #331 as the brief states. It was not compared against the live issue.
- **Hedged:**
  - "A prepare never starts anything" was checked for docker: prepare pulls the image and fills caches, and the runner container is created only in start (`docker.rs:122-162,208-211`). Native prepare was not read in full.
  - The journal survives `enroll --replace` when the state directory is kept (`main.rs:128-129,301-302`). A new state directory would make "no environment journaled" a false absence. That is documented under the operator ruling, not reopened.
  - Under ruling 3's migration, the `fleet_hosts` column order in `fleet_schema.rs` matters to the schema tests.
- **Evidence:**
  - Read in full or in the relevant part, core: `protocol/agent.rs`, `protocol/outcomes.rs`, `protocol/inventory.rs` (handshake), `protocol/events.rs`; `placement.rs` (`issue_command`, `IssueRefusal`, `host_has_authority`, `succeeded_evidence`); `registry/commands.rs` (`poll_commands`, `record_command_result`, `apply_to_placement`, `release`); `registry/handshake.rs`; `targets.rs` (`fleet_host_takes_new_work!`); `domain.rs` (`release`'s binding).
  - Read in other crates: `gridops-host-agent` `dispatch.rs`, `journal.rs`, `helper.rs`, `runtime.rs`, `supervisor.rs` (the command loop), `docker.rs` (prepare, start, cleanup, `interrupted_start`, `cleaned`), `native.rs` (cleanup, `interrupted_start`) and `main.rs` (helper modes, enroll); `gridops-reconciler/src/fleet.rs` (`tick`, `follow`, `finish`); `gridops-tart-agent` (crate shape).
  - Searched for: every `AgentOperation::Cleanup` and `"cleanup"` kind reader; the `host_commands.kind` CHECK in `migrations/0022`; `Cleaned`/`LocalAbsenceClaim` users; user-facing "never confirmed"/"repair" text.
  - Read: the #316 `handoff-A.md` and `decisions.md`, the #328 PR body, and `docs/fleet-agent.md` "Uncertain placements".
