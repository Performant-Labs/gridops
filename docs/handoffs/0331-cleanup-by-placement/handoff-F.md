# Handoff-F: Phase 6 - Clean an uncertain placement whose start was never confirmed, by placement

**Date:** 2026-12-11
**Branch:** fix/331-cleanup-by-placement (base ba59aec, T's RED)
**Issue:** #331

## What was done

**Protocol (gridops-core):**
- `crates/gridops-core/src/fleet/protocol/agent.rs`: new field-less, placement-scoped variant `AgentOperation::CleanupPlacement`. Its wire form is `{"kind":"cleanup_placement"}`, and `database_kind()` returns `"cleanup"`. `Cleanup { expected_resource }` is unchanged.
- `crates/gridops-core/src/fleet/protocol/outcomes.rs`:
  - `Cleaned.local_identity`, `LocalAbsenceClaim.resource` and `DelayedStartExclusionClaim.resource` are now `Option<LocalResourceIdentity>`, with `#[serde(default, skip_serializing_if = "Option::is_none")]`.
  - `evidence_matches` arms:
    - `Cleanup` requires `Some(expected)` in all three places, as before.
    - `CleanupPlacement` requires all three to be the same object, or all to be absent.
- `crates/gridops-core/src/fleet/protocol/inventory.rs`: `HandshakeRequest.cleans_by_placement`, with the same serde attributes as `results_flushed`, and the builder `with_cleans_by_placement()`.

**Server (gridops-core, gridops-reconciler):**
- `migrations/0057_fleet_host_cleans_by_placement.sql`: adds `fleet_hosts.cleans_by_placement INTEGER NOT NULL DEFAULT 0`.
- `crates/gridops-core/src/fleet/registry/handshake.rs`: the new-session `fleet_hosts` UPDATE writes the request's `cleans_by_placement`, true or false, next to `agent_version`.
- `crates/gridops-core/src/fleet/placement.rs`:
  - New refusal `IssueRefusal::CleanupByPlacementUnsupported`. `issue_command` reads `h.cleans_by_placement` in its IMMEDIATE transaction and refuses a `CleanupPlacement` without it. The refusal is counted and logged by the existing `refuse`.
  - The stale-epoch exemption now covers `CleanupPlacement`.
  - New pre-check helper `host_cleans_by_placement`.
  - Updated docs for `StaleEpoch` and `issue_command`.
- `crates/gridops-reconciler/src/fleet.rs`: `finish` handles an uncertain placement as follows:
  - With `RunnerStarted` evidence, it issues `Cleanup { expected_resource }`, unchanged.
  - Otherwise, if `host_cleans_by_placement`, it issues `CleanupPlacement` with the same idempotency key and TTL.
  - Otherwise it issues nothing, logs nothing and counts nothing.
  - The doc comment is updated.

**Agent (gridops-host-agent):**
- `crates/gridops-host-agent/src/dispatch.rs`: a `CleanupPlacement` arm in `execute` calls the new `Dispatcher::cleanup_by_placement`:
  - If no environment is journaled, it answers `Cleaned` with no object.
  - If a runner is bound, it uses that runner.
  - Otherwise it calls `RuntimeHelper::interrupted_start` every time, with `rebooted` taken from the environment's start:
    - `Runner`: bind the runner with `bind_local_identity`.
    - `Nothing`: answer `Cleaned` with no object.
    - `Unknown`: answer `Uncertain{LocalStateUnknown}`.
  - When it has a runner, it hands the helper the unchanged `Cleanup { expected_resource }`. The helper's `Cleaned` must name that object, or the answer becomes unknown. A `Failed` is passed on.
  - The module doc is updated.
- `crates/gridops-host-agent/src/journal.rs`: `rebooted_since_start(environment)` gives the boot of the newest `start_runner` received for that environment. It is `false` when no start was received.
- `crates/gridops-host-agent/src/docker.rs`:
  - `cleaned` now takes `Option<&LocalResourceIdentity>`. It is still the one constructor of the evidence, and its callers pass `Some(..)`.
  - `interrupted_start` waits less when `request.operation` is `CleanupPlacement`: 3 attempts, each `docker inspect` capped at 5 s, 3 s apart. The start-recovery path keeps 20 attempts at `DOCKER_LIMIT`.
- `crates/gridops-host-agent/src/native.rs`: the `cleaned(Some(expected_resource))` call site.
- `crates/gridops-host-agent/src/helper.rs`: the trait doc for `interrupted_start` now says that a cleanup by placement uses it too, and that it is unknown through `SocketHelper`.
- `crates/gridops-host-agent/src/activity.rs`: log names and phrases for the new variant (the matches are exhaustive).
- `crates/gridops-host-agent/src/supervisor.rs`: the handshake declares `.with_cleans_by_placement()`.

**User-facing text (A finding 6):**
- `docs/fleet-agent.md` ("Uncertain placements"):
  - New "A start that was never confirmed" bullet: the three resolution cases, the journal / data-directory precondition, unknown → nothing released, and the Tart and helper-socket limits.
  - New "Older agents" bullet: the agent version needed, repair as before, and that the server upgrades first.
  - The refusal paragraph now names the new reason.
- `docs/fleet-automation.md`: the `uncertain_placements` row.
- `crates/gridops-api/src/fleet/health_live.rs`: the `uncertain:<host>` detail and its comment.
- `src/features/fleet/fleet-profile-section.tsx`: the `uncertain_placements` waiting reason.

## Design decisions

- **Refusal order in `issue_command`.** The order is unknown placement, then no authority, then capability, then stale epoch, then new work withheld. The capability check comes before stale epoch so that an older agent's `CleanupPlacement` is refused for the true reason, even on an old-epoch placement.
- **The dispatcher re-checks the helper's `Cleaned` identity.** `evidence_matches` for `CleanupPlacement` accepts any single object, because the server never learned one. So the dispatcher checks that the helper's `Cleaned` names the object it was asked to clean, and otherwise reports unknown. This keeps the binding as strict as `Cleanup`'s own check. It costs nothing and can't release anything wrongly.
- **Which start sets `rebooted`.** It uses the *newest* start in the environment. If any start was received in this boot, `rebooted=false`, which is the conservative answer for native: a process from that start could still run. No start gives `false`, as A ruled.
- **Docker's shorter wait.** It is chosen from `request.operation` inside `DockerRuntime`. T's contract choice 4 allowed this, and it adds no new trait method. The per-call 5 s cap also bounds a hung daemon: worst case 3 × (5 + 3) = 24 s, under the 30 s the test checks and well inside the 55 s deadline. The start-recovery path behaves exactly as before.
- **One idempotency key.** `finish` uses the same `cleanup:<placement>:<minute>` key for both forms. Only one form applies to a placement at a time, and a duplicate is benign.
- **An interrupted `CleanupPlacement`.** It falls into `remains`'s default arm and answers unknown. The next minute's cleanup is a new command and looks again (A ruling 4).

## Reuse / extend-vs-new

Everything extends existing objects, as A's rulings 1 to 4 require:
- The `cleanup` database kind and `apply_to_placement`'s cleanup arm. No new release path; see evidence.md.
- The `InspectHost`/`Inspect` precedent for two addressings of one kind.
- `docker::cleaned`, generalised to an optional identity. It is still the single constructor, now used by docker, native and dispatch.
- `RuntimeHelper::interrupted_start`, the one lookup per runtime. No second trait method.
- `Journal::bind_local_identity`.
- The `results_flushed` handshake pattern.
- The per-session `fleet_hosts` UPDATE.
- `issue_command`'s transactional gate and `refuse`.
- `host_has_authority`'s pre-check pattern, for `host_cleans_by_placement`.

`Journal::rebooted_since_start` is a new sibling of `rebooted_since(command_id)`. It looks up the start by environment, which is the lookup A ruling 4 asks for.

## Architecture notes for A

- **Layers touched:**
  - protocol types: a new enum variant, and `Option` fields on `Cleaned` and the claims;
  - the schema: migration 0057;
  - the registry handshake;
  - placement issue gating;
  - the reconciler's `finish`;
  - the agent's dispatcher, journal and runtimes;
  - docs, the API health text and UI copy.
- **Public interface changes:**
  - `AgentOperation::CleanupPlacement`.
  - `SuccessEvidence::Cleaned.local_identity` and both claims' `resource` are `Option`. Each existing serialized `Cleaned` is byte-identical; T's test #2 pins this.
  - `HandshakeRequest::with_cleans_by_placement`.
  - `IssueRefusal::CleanupByPlacementUnsupported`.
  - `placement::host_cleans_by_placement`.
  - `Journal::rebooted_since_start`.
  - `docker::cleaned` takes an `Option` (it is `pub(crate)`).
- **Unchanged:** `HelperRequest` and the socket protocol carry no new form, because the helper only ever sees `Cleanup`. There are no new dependencies.
- **#328 tables:**
  - Release callers are unchanged, and settlement is `apply_to_placement`'s cleanup arm.
  - The new `issue_command` use is in `finish`: `CleanupPlacement` may resolve, a stale epoch is allowed, and it is capability-gated.
  - One new `IssueRefusal`.
  - No new reader of `authority_expires_at`.
- **Compatibility:** the server deploys first. An older server's `deny_unknown_fields` rejects a newer agent's handshake, as it does for `results_flushed`. The docs say so.

## Deviations from spec / wireframe

None. There is no wireframe (no new screen). The Tart and helper-socket limits follow A finding 5. They are documented, and the code does not change for them.

## Tier 1 self-check (incl. tests now GREEN)

All commands ran under the build env and the process guard.

```
cargo fmt --all -- --check                                  -> fmt-ok
cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl
                                                            -> Finished, no warnings
cargo test -p gridops-core --locked --test fleet_agent_commands --test fleet_agent_outcomes --test fleet_schema
  test result: ok. 10 passed; 0 failed     (fleet_agent_commands, incl. #1)
  test result: ok. 9 passed; 0 failed      (fleet_agent_outcomes, incl. #2)
  test result: ok. 17 passed; 0 failed     (fleet_schema, incl. the column lists)
cargo test -p gridops-host-agent --locked --test dispatch
  test result: ok. 13 passed; 0 failed     (#7-#11; #11 re-runs itself with the stand-in docker)
cargo test -p gridops-reconciler --locked uncertain
  test result: ok. 4 passed; 0 failed      (#5, #6 and #316's)
cargo test -p gridops-core --locked --lib -- a_cleanup_by_placement each_session_records
  test result: ok. 2 passed; 0 failed      (#3, #4)

cargo test --workspace --locked --no-fail-fast  (full run)
  fleet_http: test result: ok. 170 passed; 0 failed
    uncertain::an_unconfirmed_start_is_cleaned_by_placement_and_the_machine_works_again ... ok   (#12)
    uncertain::a_cleanup_by_placement_the_runtime_cannot_answer_settles_nothing ... ok           (#13)
  gridops-reconciler: 182 passed; 0 failed
  every other binary: ok, except two load flakes (both pass alone):
    gridops-core --lib: classifier_cache_contract_tests::classifying_inside_a_gitlab_write_transaction_holds_the_lock_briefly
      (the known timing flake T and #316 recorded; alone: 1 passed)
    gridops-host-agent --lib: docker::externals_tests::cleanup_removes_the_work_folder_and_the_runner_root_but_never_the_cache
      (its stand-in docker recorded no call under the parallel load; alone, 3 runs: 37 passed, 0 failed each)
```

The frontend change is one string literal. I did not run a frontend build or lint for it.

## Evidence appendix

`docs/handoffs/0331-cleanup-by-placement/evidence.md`. It records:
- the cleanup settlement arm;
- the `host_commands.kind` CHECK;
- `HostRuntime`'s Tart/unknown routing;
- the trait default and `SocketHelper` not forwarding the lookup;
- the journal's stored envelope and boot;
- `AgentOperation`'s internal tagging, which the JSON paths rely on.

## Tests that look wrong (for T)

None.

## Known issues

- The two load flakes above. The host-agent one (`cleanup_removes_the_work_folder…`) is not in T's RED list. It passed in T's run and passes alone here three times, so I put it down to load, not to this change. T may want to watch it in Phase 7.
- Under the privileged helper socket and on Tart, the "environment journaled, no runner bound" case stays uncertain and visible until repair (A finding 5). This is documented in `docs/fleet-agent.md`.
- The docs name the needed agent as "built with #331 (the first release after v0.2.0)". The release's version number is not chosen yet.

## Files changed

- crates/gridops-core/src/fleet/protocol/agent.rs
- crates/gridops-core/src/fleet/protocol/outcomes.rs
- crates/gridops-core/src/fleet/protocol/inventory.rs
- crates/gridops-core/src/fleet/registry/handshake.rs
- crates/gridops-core/src/fleet/placement.rs
- migrations/0057_fleet_host_cleans_by_placement.sql
- crates/gridops-reconciler/src/fleet.rs
- crates/gridops-host-agent/src/dispatch.rs
- crates/gridops-host-agent/src/journal.rs
- crates/gridops-host-agent/src/docker.rs
- crates/gridops-host-agent/src/native.rs
- crates/gridops-host-agent/src/helper.rs
- crates/gridops-host-agent/src/activity.rs
- crates/gridops-host-agent/src/supervisor.rs
- crates/gridops-api/src/fleet/health_live.rs
- src/features/fleet/fleet-profile-section.tsx
- docs/fleet-agent.md
- docs/fleet-automation.md
