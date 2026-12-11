# Decision journal: #318 Start commands starve behind slow prepares

## Phase 3 Architecture (A, up-front plan review) - 2026-12-11T00:57:16+00:00
- **Decided:** PASS with no block findings and 7 warn findings (docs/handoffs/0318-start-starvation/handoff-A.md).
  - (1) Sequencing: #316 has not merged, and its Phase 3 blocked (75a4419). #318 does not depend on its design, so the run goes ahead on eede8ba. The PR that merges second rebases. The shared seams are `NEXT_DELIVERY`/`poll_commands`, admission, `issue_command`'s return, `tick`/`finish`, `health_live.rs` and the `fleet_events` count.
  - Warn rulings:
    - (2) Change the `NEXT_DELIVERY` order in place. It stays bound by `host_commands_poll_idx`, `query_plan_tests.rs` stays green, and the agent and `PollBody` do not change.
    - (3) A reconciler worker on its own short schedule issues the start, and it is the only owner of the `registering` → start step. Starts are not issued in `record_command_result` (admission's documented boundary; the upstream mint exists only in the reconciler), and the whole pass is not woken. No API → reconciler wake exists.
    - (4) The prepare cap is an admission refusal beside `domains_fit` (or a set-aside like `start_gate`), with its own reason code and UI label. The scaler does not change, because `machine_ready` already throttles on a queued intent. Configuration has no dominant pattern; the recommendation is per host through the budget seam.
    - (5) The pull check stays in `DockerRuntime::prepare`, through `docker()` with a time-limit parameter. The agent gets no HTTP registry client.
    - (6) Visibility uses a `fleet.command.*` event through `audit_and_event` in `cancel_undeliverable`, a `tracing::warn!`, and a per-host live concern. There is no metrics crate, no counter column, and preferably no `HostLiveStats` field.
    - (7) A baseline for the sweep: four kinds have writers and eight have none.
- **Assumed:**
  - With no `survey.md`, the brief's "Notes for the implementor" are the Reuse map.
  - The operator started this run knowing #316 is blocked. The run was set up five minutes after #316 stopped, but that is not confirmed.
  - The API and the reconciler are separate processes, from `compose.yaml` and the separate `main` functions. The deployed topology on Mars was not checked.
- **Hedged:**
  - Item 4's saving: a `docker pull` of an unchanged tag already fetches only the manifest. Where Io's 9–56 s goes was not measured.
  - Item 3: a capped intent is still subject to `QUEUE_TIMEOUT_MILLIS` (10 min), so AC3's "not lost" depends on prepares clearing within it.
  - The start worker's read of `registering` placements through `placement::placements` (`json_each` IN) is assumed to use `workload_placements_state_idx`. A plan test should pin it.
- **Evidence:**
  - Read in full or in the relevant part: `fleet/registry/commands.rs` (all); `fleet/registry/query_plan_tests.rs` (all); `fleet/admission.rs` (header, `admit_operation`, `diagnose`, `candidates`, `pool_has_capacity`, `insert_admission`, `build_prepare_envelope`); `fleet/start_health.rs`; `fleet/placement.rs` (`placements`, `issue_command`); `fleet/targets.rs` (`machine_ready`); `fleet/registry/mod.rs` (`audit_and_event`).
  - Read in other crates: `gridops-reconciler/src/fleet.rs` (all); `main.rs` (`main`, `run_passes`, `watch_vm_slots`, workers); `tart_lane.rs` (header); `gitlab_poll.rs` (worker); `gridops-api/src/fleet/commands.rs` (all); `health_live.rs` (`collect_live` concerns); `gridops-host-agent/src/client.rs` (poll); `supervisor.rs` (the command loop); `docker.rs` (`prepare`, `docker()`); `tests/docker_runtime.rs` (the stand-in); `gridops-manager/src/main.rs` (`ensure_image`).
  - Searched for: writers of `host_commands` and callers of `issue_command`; every reconciler wake (`notify_one`, `wake`); digest and pull code; readers of `start_deadline_expired`, `start_failures_last_hour` and the admission reason codes; tracing use in core.
  - Checked: #316's state (`gh issue view 316`, `git log` of `fix/316-authority-deadlock`) and its `brief.md`, `handoff-A.md` and `decisions.md` at 75a4419.
