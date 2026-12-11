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

## Phase 4 Tests RED (T) - 2026-12-11T07:30:00+00:00
- **Decided:**
  - RED is valid: 13 tests plus the schema test's column lists (docs/handoffs/0331-cleanup-by-placement/handoff-T-red.md).
    - Protocol: the wire form, and `Cleaned` with or without an object.
    - Core: the `issue_command` capability gate with the stale-epoch exemption, and the per-session handshake write.
    - Reconciler: `finish` issues a cleanup by placement and stays silent for an older agent, and the confirmed-start guard.
    - Agent dispatch: AC1 to AC5, plus Docker's lookup by name within 30 s.
    - e2e: AC1 with AC4, and AC5.
  - The names T pinned: `{"kind":"cleanup_placement"}`, the handshake field `cleans_by_placement`, and the column `fleet_hosts.cleans_by_placement INTEGER NOT NULL DEFAULT 0`. The agent's lookup goes through `RuntimeHelper::interrupted_start`.
  - Tests build the new command and the `Cleaned` evidence with no object from JSON. Every binary therefore compiles on today's code.
  - The existing `Cleaned` fixtures were rebuilt through the wire form, so ruling 2's `Option` change needs no test edit by F.
- **Assumed:**
  - The handshake field and the column take A's example name, `cleans_by_placement`.
  - The refusal reason's name is left to F: the tests only require `Refused(_)` and the count.
  - Docker's "soon" means under 30 s, about half the 55 s deadline. A gave no number.
- **Hedged:**
  - The e2e tests #12 and #13 were not probed past their setup, because they need the agent side. The setup itself runs on today's code. Their later assertions follow #316's proven pattern.
  - On the scratch copy, #3 to #5 were shown to pass with minimal stubs. #5's answer named an object there, because the stub kept the identity required.
  - The core timing check `classifying_inside_a_gitlab_write_transaction_holds_the_lock_briefly` failed under load and passes alone. This is the known flake.
- **Evidence:**
  - Base 4fd6f4b with the tests: fmt is clean and clippy `-D warnings` exits 0.
  - Results: core commands 9/1, outcomes 8/1, schema 15/2, lib 445/3, reconciler 180/2, host-agent dispatch 8/5 (other binaries green), fleet_http 168/2.
  - Today's failures: `unknown variant cleanup_placement` and `unknown field cleans_by_placement`. Interface-only stub (`/tmp`, removed): each test fails on its behavioural assertion, listed in the handoff.
  - Mutation: removing `CleanupPlacement` from the stale-epoch exemption fails #3 with `Refused(StaleEpoch)`.

## Phase 6 Implementation (F) - 2026-12-11T08:30:00+00:00
- **Decided:**
  - Implemented A's rulings 1 to 4 as T pinned them: `AgentOperation::CleanupPlacement` (`{"kind":"cleanup_placement"}`, stored as `cleanup`); an optional identity on `Cleaned` and both claims, with an `evidence_matches` arm for the placement form; `HandshakeRequest.cleans_by_placement`, written to `fleet_hosts` (migration 0057) by every new session; the gate inside `issue_command`'s transaction (`IssueRefusal::CleanupByPlacementUnsupported`), with the stale-epoch exemption extended; and a silent pre-check in `finish`.
  - The agent resolves the placement in `Dispatcher::cleanup_by_placement`. A bound runner is used as it is. Otherwise `interrupted_start` is asked again each time, with `rebooted` from the newest start in the environment (`Journal::rebooted_since_start`). If no environment is journaled, the answer is absence. The helper only sees the unchanged `Cleanup`, and its `Cleaned` must name the object it was asked to clean.
  - Docker's lookup for a cleanup by placement makes 3 attempts with 5 s per call, chosen from the request's operation. Start recovery is unchanged.
  - `docker::cleaned` takes an optional identity. It stays the single constructor.
  - The user-facing text in the two docs, the health detail and the UI waiting reason now says that a newer agent's cleanup settles an unconfirmed start, and that an older agent's placement still needs the repair.
- **Assumed:**
  - The needed agent is named "built with #331 (the first release after v0.2.0)", because no version number is chosen yet.
  - The host-agent lib test `cleanup_removes_the_work_folder…`, which failed once in the full parallel run, is a load flake. It passes alone three times and is untouched by this change's code paths (`Cleanup` with a known identity, through `cleaned(Some(..))`).
- **Hedged:**
  - The frontend string change was not built or linted.
  - The Docker lookup's 5 s cap per call could answer unknown on a heavily loaded daemon. The reconciler asks again a minute later, and nothing is released meanwhile.
- **Evidence:**
  - fmt clean, and clippy `-D warnings` exits 0.
  - T's tests: fleet_agent_commands 10/0, fleet_agent_outcomes 9/0, fleet_schema 17/0, dispatch 13/0, reconciler `uncertain` 4/0 (182/0 in full), core lib #3 and #4 2/0, fleet_http 170/0 (#12 and #13 ok).
  - Full workspace: green except two load flakes that pass alone.
  - Source facts are in evidence.md.

## Phase 7 Verify GREEN + Tier 2 (T) - 2026-12-11
- **Decided:**
  - GREEN confirmed: fmt, clippy `-D warnings` and the full workspace suite pass with 0 failures; all 13 authored tests pass. Tier 2 is clean, so no BLOCK.
  - No test was repaired; F flagged none as wrong, and none was.
  - No additions to evidence.md.
- **Assumed:**
  - F's two load flakes are load-only: neither recurred in a full run.
- **Hedged:**
  - The frontend copy change was not built or linted (no `node_modules` in the worktree); reviewed by eye.
- **Evidence:**
  - Mutation spot-check: forcing `rebooted=false` in `cleanup_by_placement` fails the "looks again" test with `[true, false]` vs `[true, true]`; reverted, tree clean.

## Phase 7 Anti-duplication gate (A) - 2026-12-11
- **Decided:**
  - PASS: F extended the existing `cleanup` kind, `evidence_matches`, `issue_command`, `interrupted_start` and the handshake pattern. No parallel path.
  - Two warns recorded and not blocking: `rebooted_since_start` repeats the boot comparison of `rebooted_since`; docker `interrupted_start` branches its retry budget on the operation.
- **Assumed:**
  - No survey.md exists, so A's own handoff-A.md rulings 1 to 4 served as the Reuse map.
- **Evidence:**
  - Diff 467e5f6..3eabf37 read for core protocol, placement, handshake, host-agent dispatch, docker, journal, reconciler `finish` and migration 0057.
