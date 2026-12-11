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
  - linux-host-i is most likely pinned to the lossy host by a profile host selector, not by grants. Two pools on the same org target can be separated only that way. This is not checked against the production database.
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

## Phase 3 Architecture (A, up-front plan review, round 2) - 2026-12-11T00:59:37+00:00
- **Decided:** PASS: no block findings and 7 warn rulings (docs/handoffs/0316-authority-deadlock/handoff-A.md; round 1 is preserved below it, so the brief's references to findings 3 to 10 stay valid).
  - Both round-1 BLOCKs are resolved:
    - B-1 by option 1b: settle only on `Cleaned { local_absence }` through `apply_to_placement` → `release`.
    - B-2 by option 2B: one grant, so `issue_command`, `poll_commands`, the agent poll and `validate_against` pass unchanged, and an explicit new-work predicate covers every insert path (admission's prepare and `issue_command`'s start).
  - Warn rulings:
    - (11) Fleet health's `uncertain:<host>` cannot call the admin-gated `unconfirmed_placements` from the principal-free `collect_live`. Move its SELECT into a principal-free helper that `host_live_reads` also calls. This corrects round 1's finding 6.
    - (12) Queue eligibility is per (job, pool) over the platforms that match the job: an `eligible` column on `pool_platforms!` rows, and `authorized_backends!` correlated on a profile alias.
    - (13) The new-work predicate is one `#[macro_export]` SQL macro in `fleet::targets`. `reconciled()` does not keep a second copy, and `diagnose` gets its own step for it.
    - (14) Apply the predicate inside `issue_command`'s IMMEDIATE transaction for `StartRunner`, and keep it in `host_has_authority`.
    - (15) `poll_commands` is "may resolve". Already-pending new work is delivered within its deadline, which matches today's 30 s window. `authorize_output` and handshake liveness are added to the sweep.
    - (16) The refusal count's table must be named; it is written in `issue_command`'s transaction and grows once per pass on a host with no authority.
    - (17) F chooses between dropping the uncertain clause from `reconciled()` and changing the grant, and states which.
- **Assumed:**
  - The driver could not read the earlier BLOCK findings. B-1 and B-2 are the two items of round 1's `### BLOCK findings`, in order.
  - Without `survey.md`, the brief's Design and Notes serve as the Reuse map.
- **Hedged:**
  - Ruling 12's per-platform eligibility covers mixed-platform pools. AC5 tests only single-platform pools, so T may add a mixed-pool case.
  - It is not verified that the agent's journal survives `recover_host` or re-enrollment. Design 6 leaves that to F's test or to a stop-and-report.
- **Evidence:**
  - Read: the amended brief and round 1's handoff-A.
  - Read in the relevant part: `fleet/registry/inventory.rs` (heartbeat, `reconciled`, `work_authority`); `fleet/registry/commands.rs` (`poll_commands`, `NEXT_DELIVERY`, `UNDELIVERABLE`, `apply_to_placement`, `release`, `settle_unreceived`, `cancel_undeliverable`); `fleet/placement.rs` (`host_has_authority`, `issue_command`); `fleet/admission.rs` (`diagnose`, `candidates`, `host_selector_matches`, the insert sites); `fleet/targets.rs` (`authorized_backends!`, `pool_blocked_hosts`, `choose_platform`); `fleet/registry/queries.rs` (`profile_selector_predicate`, `host_live_reads`); `fleet/registry/unconfirmed.rs`; `fleet/registry/output.rs:285-310`; `fleet/registry/handshake.rs:160-200`; `fleet/protocol/agent.rs` (`validate_against`); `autoscaling.rs` (the macros, both candidate queries, `QueuedJobCandidate`, `assign_queued_jobs`); `fleet/retry.rs`; `gridops-reconciler/src/fleet.rs` (`tick`, `register_and_start`, `follow`, `finish`); `gridops-host-agent/src/supervisor.rs` (the heartbeat grant and poll gate); `docker.rs:1290-1310`; `gridops-api/src/fleet/health_live.rs` (the module contract and the uncertain concern).
  - Searched for: every reader of `authority_expires_at`; every `INSERT INTO host_commands` and `INSERT INTO workload_placements`; writers of `state='uncertain'`; readers of the observation-session state; `macro_rules!` and `#[macro_export]` sites; module order in `fleet/mod.rs`.

## Phase 4 Tester (T, RED) - 2026-12-11
- **Decided:** RED is valid. 13 new tests, each failing at the assertion of the behaviour it pins (docs/handoffs/0316-authority-deadlock/handoff-T-red.md):
  - 6 e2e in `crates/gridops-api/tests/fleet_http/uncertain.rs`: AC1/AC4, AC2 ×3 (failed, unanswered, undelivered over a day), AC3 retry, AC7 stale epoch.
  - 2 core admission tests: AC3 admission and the scaler checks plus AC4; AC3 start issue inside `issue_command` (ruling 14).
  - 2 reconciler tests: AC6 log and count, duplicate neither (ruling 16); AC3 `register_and_start` with no GitHub registration, then AC4.
  - 3 core queue integration tests: AC5 GitHub (older pool) and GitLab (Choose first), and per-platform eligibility (ruling 12).
- **Assumed:**
  - T pinned names the brief leaves open:
    - admission reason `uncertain_placements` (ruling 13);
    - `fleet_hosts.refused_command_count` (ruling 16 allowed host or placement; T chose host);
    - the warning is a `WARN` line with the placement ID and `cleanup`;
    - the `uncertain:<host>` detail contains the placement IDs and "new work".
  - F proposes a different name through O; T changes the test.
  - The `issue_command` return type is deliberately not pinned. Tests read the inserted rows through a new `issue` helper, so F's enum change needs no test edits.
- **Hedged:**
  - The AC7 test asserts the desired outcome: an old-epoch cleanup is delivered and settles the placement. Design 6 allows a stop-and-report if that can't be built, and T would then replace the test per O's ruling.
  - The later steps of the e2e tests can't run on today's code. T checked them with a temporary local removal of the uncertain clause in `reconciled()`, reverted at once and not in the diff. That check found one setup flaw (the unanswered-cleanup sweep needs a poll) and T fixed it.
  - Room::load has no separate test; it shares `authorized_backends!` with `machine_ready` and `machine_available`.
  - One unrelated timing test (`classifier_cache_contract_tests`, 65 ms > 50 ms) failed under parallel-build load and passes alone.
- **Evidence:**
  - Ran `cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl`: exit 0.
  - Ran `cargo fmt --all -- --check`: clean.
  - Ran `cargo test -p gridops-core --lib` (440 pass / 3 fail: 2 new, 1 timing flake), `--test fleet_queue_eligibility` (3 new fail), `-p gridops-reconciler` (174 / 2 new), and `-p gridops-api --test fleet_http` (160 / 6 new).
  - Read: brief, handoff-A (both rounds); `placement.rs` (`issue_command`, `host_has_authority`); `inventory.rs` (`reconciled`, `work_authority`, heartbeat); `commands.rs` (`poll_commands`, `apply_to_placement`, `release`, `cancel_undeliverable`); `admission.rs` (`diagnose`, `candidates`); `targets.rs` (`authorized_backends!`, `machine_ready`, `Room`); `autoscaling.rs` (ownership and candidate queries); `retry.rs`; reconciler `fleet.rs`; host-agent `dispatch.rs` (ownership by placement and generation, not epoch); `registry/mod.rs` (recovery's epoch bump); `health_live.rs`.

## Phase 5 Feature Implementor (F) - 2026-12-11
- **Decided:** Implemented 1b + 2B against T's RED suite; all 13 new tests are GREEN (docs/handoffs/0316-authority-deadlock/handoff-F.md).
  - Ruling 17: `reconciled()` drops its uncertain clause, so the session becomes `ready` and gets the one grant. The uncertain rule now exists once, as `fleet_host_takes_new_work!` in `fleet::targets`.
  - Ruling 13: `diagnose` gets a `settled` step after `online`, with the reason `uncertain_placements`.
  - Ruling 14: the predicate sits inside `issue_command`'s IMMEDIATE transaction (for start and prepare) and in `host_has_authority`.
  - Ruling 12: `fleet_authorized_backends!($profile)` correlates on a profile id literal. `authorized_backends!()` is it with `"?"`, so its callers' binds are unchanged. `fleet_platform_eligible!` adds the selector rule (`fleet_profile_selects_host!`, which `profile_selector_predicate` now uses), and `pool_platforms!` gets an `eligible` column (1 on the built-in branch).
  - `QueuedJobCandidate.eligible`; `assign_queued_jobs` treats an ineligible (job, pool) pair as having no room.
  - Ruling 7: `issue_command` returns `IssuedCommand { Issued, Duplicate, Refused(IssueRefusal) }`. A refusal is counted in `fleet_hosts.refused_command_count` (migration 0055) in the same transaction, then logged with `tracing::warn!`.
  - Ruling 11: `unconfirmed::host_unconfirmed` is the principal-free SELECT. `unconfirmed_placements` calls it after its admin gate, `host_live_reads` carries the ids on `HostLiveRead.uncertain_placements`, and the `uncertain:<host>` detail names them and says that new work is withheld.
  - Design 6: the stale epoch is real, and a delivered cleanup does reach the placement. No stop-and-report is needed. A cleanup (and only a cleanup) is issued for a placement of an earlier epoch. Its row keeps the placement's epoch, which the FK requires; its envelope is sealed to the host's current epoch, which the agent checks. `UNDELIVERABLE` cancels a command on an epoch change only when neither its row epoch nor its sealed epoch is current.
- **Assumed:**
  - An uncertain placement with no `RunnerStarted` evidence can't be cleaned: the agent matches `expected_resource` against the journal's local identity, which the server never learned. It stays uncertain and listed until the admin repair (design 1, third bullet).
  - Typecheck (`tsc`) needs the generated route tree that `vite build` writes. It is not part of AC10 and was not run as part of it.
- **Hedged:**
  - A `running` placement left on an earlier epoch (recovered while running) now has its per-pass inspect refused with `StaleEpoch`, which is logged and counted each pass. Before this change it was refused silently. This is not new stranding, but it is new log volume, and A may want it noted.
  - The refusal count grows by one per pass for a host with no authority (ruling 16 accepted this).
- **Evidence:**
  - The tests were run under the build env and process guard: `cargo test -p gridops-core --test fleet_queue_eligibility` (3/3), `-p gridops-core --lib`, `-p gridops-reconciler` (176/176), and `-p gridops-api --test fleet_http` (166/166).
  - `cargo test --workspace --no-fail-fast` leaves four test-only failures for T, listed in handoff-F: `fleet_schema` ×2 (the 0055 column isn't in the expected added-columns lists) and `gitlab_pool_fleet` ×2 (they pin the pre-#316 ownership of a pool with no eligible host).
  - `cargo fmt --check` and clippy `-D warnings` pass. So do `npm run lint` and `npm test` (764/764).
  - Read: `dispatch.rs` (cleanup ownership), `journal.rs` (`placement_environment`), `protocol/agent.rs` (`validate_binding`), `0022_fleet_foundation.sql` (the `host_commands` FKs), `commands.rs` (`NEXT_DELIVERY`, `UNDELIVERABLE`, `UNRECEIVED`, `apply_to_placement`) and `webhooks.rs` (`scale_for_queued_job`).

## Phase 7 Tester (T, GREEN) - 2026-12-11
- **Decided:** The suite is GREEN. T repaired the four tests F flagged, all test-only; no production file was touched (docs/handoffs/0316-authority-deadlock/handoff-T-green.md).
  - `fleet_schema.rs`: the 0055 column `fleet_hosts.refused_command_count` is added to `FLEET_ADDED_COLUMNS`, to the inline added-columns list of the 0046 upgrade test, and to `ADDED_BY_0050` (so the byte-for-byte definition comparison strips it).
  - `gitlab_pool_fleet.rs` (two tests): `gl-pool` is unlinked from `conn-project` in them. They count a pool's own GitHub and GitLab jobs (#181); with `gl-pool` linked, the machine-less `gh-pool` correctly passed the GitLab job on to it (#316 design 4), and `fleet_queue_eligibility.rs` already pins that fall-through.
- **Assumed:** A pool whose every candidate is ineligible keeps the job as `over_capacity` (F's design). The two repaired tests now rely on it: `gh-pool` is the only candidate and keeps both jobs though it has no machine.
- **Hedged:** The `classifier_cache_contract_tests` timing check failed once under full-workspace load and passes alone, as it did in T-red and F's runs. It is unrelated to this change.
- **Evidence:** Full `cargo test --workspace --locked --no-fail-fast`: 1532 passed, 1 failed (the timing check). Fmt, clippy, `npm run lint` and `npm test` (764/764) pass. A mutation of `fleet_host_takes_new_work!` (never true) failed 8 of the new gating tests; the mutation was reverted.

## Phase 7 Architecture Reviewer (A, anti-duplication) - 2026-12-11
- **Decided:** PASS (docs/handoffs/0316-authority-deadlock/handoff-A-dup.md). F extended the named objects (`authorized_backends!`, `profile_selector_predicate`, the `unconfirmed_placements` SELECT, `HostLiveRead`, the `uncertain:<host>` concern, `QueuedJobCandidate`/`assign_queued_jobs`, `pool_platforms!`, `issue_command`). Rulings 11 to 14 hold.
- **Assumed:** the new exported macros, `IssuedCommand`/`IssueRefusal` and migration 0055 are the objects the rulings call for, not parallel paths.
- **Hedged:** admission's Rust `host_selector_matches` remains a separate expression of the selector rule (pre-existing, warn only).
- **Evidence:** read the production diff `f260d68..ee240ca` in full (core, reconciler, API) and grepped the readers of `authority_expires_at` and `profile_host_selectors`.
