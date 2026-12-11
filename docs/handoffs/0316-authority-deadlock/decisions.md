# Decision journal: #316 An uncertain placement deadlocks its host

## Phase 3 Architecture (A, up-front plan review) - 2026-12-11T00:40:12+00:00
- **Decided:** BLOCK: 2 block findings and 8 warn findings (docs/handoffs/0316-authority-deadlock/handoff-A.md).
  - (1) [correctness] "Resolve from inventory" has no data source. `InventoryReport` holds domains, backends, interactive sessions and samples; the agent sends one root domain and no per-placement runtime object. Built as written, it gives false `local_absence_proven_at` and releases capacity under live containers. The brief picks 1a (a protocol and agent extension, where an absent collection means "no evidence") or 1b (rely on the agent's existing `Cleaned { local_absence }` cleanup proof).
  - (2) [completeness] "Allow resolving commands without full authority" names only `issue_command`. Delivery is gated again in `poll_commands`, the agent's `Supervisor::commands` poll loop and `validate_against`. The brief picks 2A (a narrow grant carried end to end, including a `HeartbeatResponse` field and a compatibility rule for `deny_unknown_fields`) or 2B (one grant, with an explicit "no new work while uncertain" predicate in admission, `authorized_backends!` and the start issue; server-only).
  - Warn rulings:
    - (3) Queue eligibility is one `#[macro_export]` SQL fragment owned by `fleet::targets`. It honours profile host and tag selectors, and a pool with a built-in-host path counts as eligible. `autoscaling.rs` splices it in, with no import of `fleet`.
    - (4) Eligibility goes once into `QueuedJobCandidate` / `assign_queued_jobs`, so both the scaler and the display views agree. There is no GitLab-only path.
    - (5) Counting is a DB-persisted count, not a new metrics facility.
    - (6) Extend the `uncertain:<host>` live concern.
    - (7) `issue_command` returns a type that separates "refused" from "duplicate key".
    - (8) Settlement reuses the registry's `release` helpers.
    - (9) A baseline list for the sweep.
    - (10) The stale-epoch case is plausibly real.
- **Assumed:**
  - With no `survey.md`, the brief's "Notes for the implementor" are the Reuse map.
  - linux-io is most likely pinned to Io by a profile host selector, not by grants. Two pools on the same org target can be separated only that way. This is not checked against the production database.
  - The brief's spec text is issue #316 as the brief states. It was not compared against the live issue.
- **Hedged:**
  - The 1b path relies on the docker helper answering `cleaned` for a missing container (`docker.rs:1308`), and on the agent journal never deleting environments, so dispatch still owns the identity (`journal.rs` has no environment DELETE). This comes from reading the code. Per the fixture-first rule, T/F should pin it with a test of the real dispatch path.
  - Native and tart cleanup of an already-removed resource were not read.
  - Option 2B changes what `authority_expires_at` means. Its safety depends on the sweep finding every reader that treats it as "may take new work".
- **Evidence:**
  - Read in full or in the relevant part: `fleet/placement.rs`; `fleet/registry/inventory.rs`; `fleet/registry/commands.rs`; `fleet/registry/unconfirmed.rs`; `fleet/protocol/inventory.rs` (the report, heartbeat and response types); `fleet/protocol/agent.rs` (`validate_against`); `fleet/admission.rs` (`candidates`, `host_selector_matches`, `pool_has_capacity`); `fleet/targets.rs` (`pool_blocked_hosts`, `authorized_backends!`, `machine_ready`, `machine_available`); `fleet/registry/queries.rs:1066`; `fleet/registry/mod.rs:560-640` (the recovery epoch bump); `autoscaling.rs` (ownership, candidates, `assign_queued_jobs`, the macros).
  - Read in other crates: `gridops-reconciler/src/fleet.rs` (`tick`, `follow`, `finish`, `expire_registering`); `gridops-host-agent/src/supervisor.rs` (the heartbeat and poll loops); `dispatch.rs` (cleanup ownership); `docker.rs` (`missing`, `cleaned`); `gridops-api/src/fleet/health_live.rs` (the `uncertain:<host>` concern); `gridops-api/src/webhooks.rs` `scale_for_queued_job`.
  - Searched for: callers of `issue_command` and `host_has_authority`; writers of `local_absence_proven_at`; counter and metrics facilities (none); uses of `profile_host_selectors`.
  - Read: the #310 `handoff-A.md` and `decisions.md` for the conventions.
