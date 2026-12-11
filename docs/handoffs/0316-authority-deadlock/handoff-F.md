# Handoff-F: Phase 5 - Break the uncertain-placement authority deadlock (#316)

**Date:** 2026-12-11
**Branch:** fix/316-authority-deadlock (base f260d68, T-red)
**Issue:** #316

## What was done

- `migrations/0055_fleet_host_refused_commands.sql` (new): `fleet_hosts.refused_command_count INTEGER NOT NULL DEFAULT 0`. This is the persisted refusal count (T's choice 2, ruling 16).
- `crates/gridops-core/src/fleet/targets.rs`: the new-work rule and queue eligibility, defined once as `#[macro_export]` SQL macros:
  - `fleet_host_takes_new_work!($host)`: no placement on the host, of any epoch, is `uncertain` (ruling 13).
  - `fleet_profile_selects_host!($profile, $backend)`: the profile pin and tag selector rule, moved here from `queries.rs`.
  - `fleet_authorized_backends!($profile)`: the old `authorized_backends!` body, correlated on a profile-id literal and including the new-work rule. The local `authorized_backends!()` is now `fleet_authorized_backends!("?")`, so `machine_ready`, `machine_available` and `Room::load` keep their binds (ruling 12).
  - `fleet_platform_eligible!($profile)`: `EXISTS (authorized backends AND selector)`, which binds the heartbeat cutoff and now (rulings 3 and 12).
- `crates/gridops-core/src/fleet/registry/queries.rs`:
  - `profile_selector_predicate()` returns `fleet_profile_selects_host!("p","b")`, so there is no second copy of the rule.
  - `HostLiveRead.uncertain_placements` (the ids, oldest first) is filled by `host_live_reads` from `unconfirmed::host_unconfirmed` (ruling 11).
- `crates/gridops-core/src/fleet/registry/unconfirmed.rs`:
  - The SELECT of `unconfirmed_placements` moved into `pub(super) host_unconfirmed(conn, host_id)`, which needs no principal. `unconfirmed_placements` calls it after its admin gate, so there is one SQL and no invented principal.
  - The module comment no longer says the host loses work authority.
- `crates/gridops-core/src/fleet/registry/inventory.rs`: `reconciled()` drops its uncertain clause (ruling 17, first build). A reconciling session with a current complete inventory becomes `ready` and gets the one grant. The comment at the transition is updated.
- `crates/gridops-core/src/fleet/registry/commands.rs`: `UNDELIVERABLE` treats a pending command as stranded by an epoch change only when neither its row's `host_epoch` nor its envelope's sealed `host_epoch` is the host's current one. The old test was the row epoch alone. This differs only for a stale-epoch cleanup (see design 6 below). Every other row behaves exactly as before, including fixture rows whose payload carries no epoch.
- `crates/gridops-core/src/fleet/placement.rs`:
  - `issue_command` returns `IssuedCommand { Issued(CommandId), Duplicate, Refused(IssueRefusal) }`. The refusal reasons are `UnknownPlacement`, `NoAuthority`, `StaleEpoch` and `NewWorkWithheld`.
  - A refusal adds 1 to `refused_command_count` in the same IMMEDIATE transaction, then logs `tracing::warn!(placement, command, reason)`. A duplicate does neither.
  - A start or prepare is refused while any placement on the host is uncertain. This check runs inside the transaction (ruling 14).
  - A cleanup alone may address a placement of an earlier epoch (design 6).
  - `host_has_authority` adds the new-work rule.
- `crates/gridops-core/src/fleet/admission.rs`:
  - `candidates` adds `fleet_host_takes_new_work!("h")`.
  - `diagnose` gets a `settled` step after `online`, with the reason `uncertain_placements` (T's choice 1, ruling 13).
- `crates/gridops-core/src/autoscaling.rs`:
  - `pool_platforms!` gets an `eligible` column: 1 on the built-in-host branch, `fleet_platform_eligible!("profile.id")` on the fleet branch. It binds arch, cutoff and now (`platform_eligibility()`).
  - The GitHub label match is extracted into `github_platform_runs_job!()`. It is used both for compatibility (the JOIN, unchanged) and for the new `eligible` column ("some platform that runs the job is eligible").
  - The GitLab `eligible` column means "some platform is eligible".
  - `QueuedJobCandidate.eligible`. `assign_queued_jobs` treats an ineligible (job, pool) pair as having no room, so `queued_job_owners` and `waiting_owners` change together.
  - The `pool_choice_tier!` order is untouched. There is no GitLab-only path.
- `crates/gridops-reconciler/src/fleet.rs`: the four `issue_command` callers are updated. `start_with_material` uses `.issued().is_some()`; the cleanup and inspect calls discard the answer, since a refusal is logged and counted inside. The `finish` doc says why an uncertain placement with no confirmed start isn't cleaned.
- `crates/gridops-api/src/fleet/health_live.rs`: the `uncertain:<host>` detail now ends "… {name} takes no new work until the agent's cleanup proves it/them gone: {ids}." It uses `HostLiveRead.uncertain_placements`. There is no new concern key and no new read.
- `src/features/fleet/fleet-profile-section.tsx`: waiting-reason text for `uncertain_placements`.
- `docs/fleet-agent.md`: a new "Uncertain placements" section (AC9). `docs/fleet-automation.md`: an `uncertain_placements` row in the queue-reason table.

## Design decisions

- **Ruling 17: drop the clause from `reconciled()`, rather than changing the grant.** Then `ready` means "inventory reconciled", one rule holds the uncertain condition (`fleet_host_takes_new_work!`), and agents never see a `reconciling` session with authority. The agent ignores `HeartbeatResponse.state`, and nothing in the API or UI reads the session state.
- **The new-work kinds in `issue_command` are `StartRunner` and `PrepareEnvironment`.** Prepare never goes through `issue_command` today (admission inserts it, and admission is gated), but it is new work, so the gate covers it if a caller ever issues one.
- **Logging lives in core (`issue_command`), not in the reconciler,** so every caller is covered by one warning and one count, written in the refusing transaction. T's log capture includes the `gridops_core` target.
- **Count on the host, not the placement.** This is T's pinned choice 2, and ruling 16 allowed either. Fleet health reads per host.
- **Per (job, pool) eligibility** (ruling 12): a pool is eligible for a job when some platform that runs the job is eligible. The test of the mixed Linux and macOS pool pins this.
- **When every candidate pool is full or ineligible,** the job stays with the first one, as `over_capacity`. This keeps "a queue with nowhere to go looks the same". I did not add a "first eligible" fallback.
- **Design 1, third bullet (an uncertain placement with no `RunnerStarted` evidence):** no cleanup can address it. The agent runs a cleanup only when `expected_resource` equals the local identity its journal bound to the placement (`dispatch.rs:259-273`). The server learns that identity only from `RunnerStarted`. So the placement stays uncertain and listed in `uncertain:<host>` and on the machine page, until the administrator's existing repair (`repair_unconfirmed`) settles it. Nothing releases it without proof. **For the PR body:** "An uncertain placement whose start the agent never confirmed is not cleaned automatically: the agent cleans only the runtime object its journal recorded for the placement, which the server never learned. It stays uncertain, named in fleet health, until an administrator repairs it."
- **Design 6 (stale epoch): stranded today, and now fixed. No stop-and-report.** A placement of epoch 1 on a host recovered to epoch 2 was stranded twice over:
  1. `issue_command` required `p.host_epoch=h.epoch`.
  2. Even if it had issued the cleanup, `UNDELIVERABLE` would cancel any command whose row epoch isn't the host's.

  The fix:
  - The `host_commands` row must keep the placement's epoch, because the composite FK `(placement_id,host_id,backend_id,host_epoch)` references `workload_placements`.
  - The envelope is sealed to the host's current epoch, which the agent's `validate_binding` requires.
  - `UNDELIVERABLE` lets a command through when its sealed epoch is current, even if its row epoch is not.
  - The agent finds the environment by (placement, generation), not epoch, so its journal still owns the runner, and its `Cleaned` answer settles the placement through the same `release` path.
  - Only a cleanup is allowed across epochs. An inspect, start or prepare is refused with `StaleEpoch`.
  - `UNRECEIVED` is left on the row epoch on purpose. A stale-epoch cleanup lost to an earlier session is not "settled back to running", which would send an old-epoch placement to `follow`, whose inspect can't reach it. It goes uncertain at its deadline instead, and `finish` re-issues it.

## Reuse / extend-vs-new

- **Extended, not duplicated:**
  - `authorized_backends!`, now `fleet_authorized_backends!` behind the old name.
  - `profile_selector_predicate`, now the shared macro.
  - The `unconfirmed_placements` SELECT, now `host_unconfirmed`.
  - `HostLiveRead`.
  - The `uncertain:<host>` concern.
  - `QueuedJobCandidate` and `assign_queued_jobs`.
  - `pool_platforms!`.
  - `issue_command`'s return type, changed in place.
  - The settlement path: `apply_to_placement`, then `release`, unchanged.
- **New objects, each required by a ruling:** the four exported macros (rulings 3, 12 and 13), `IssuedCommand` and `IssueRefusal` (ruling 7), the migration (ruling 16), and `github_platform_runs_job!()`. That last one is an extraction of existing SQL so that compatibility and eligibility share one label rule.
- No admission SQL is copied into autoscaling, and autoscaling calls no `fleet` function. It splices the exported macros, as it already does `pool_choice_tier!`.

## Architecture notes for A

- **Layers:** core (fleet registry, admission, placement, targets, autoscaling), reconciler (callers only), API (health detail only), UI (one string), docs, and one migration.
- **Public interface change:** `placement::issue_command` now returns `IssuedCommand`, not `Option<CommandId>`. There are four production callers (reconciler `fleet.rs`) and the tests' `issue` helper, which discards the answer.
- **New exported macros:** `fleet_host_takes_new_work!`, `fleet_profile_selects_host!`, `fleet_authorized_backends!` and `fleet_platform_eligible!`.
- **New public field:** `HostLiveRead.uncertain_placements`.
- **Dependency direction is unchanged.** `fleet::targets` owns the macros; `autoscaling` and `registry` invoke them by path (`crate::…!`), as `fleet_machine_now!` is used.
- **Invariant change:** a `host_commands` row's `host_epoch` now means "the placement's epoch". It equals the envelope's sealed epoch except for a stale-epoch cleanup. `UNDELIVERABLE` cancels on an epoch change only when neither epoch is current. `UNRECEIVED` deliberately keeps the row epoch (see above).
- **Sweep (AC8): every `issue_command` caller, with its verdict.**

  | Caller | Kind | Verdict |
  |---|---|---|
  | `fleet.rs` `start_with_material` | start | may take new work. Gated inside `issue_command`; `register_and_start` pre-checks `host_has_authority` (rule included). Tests #8 and #10. |
  | `fleet.rs` `follow`, deleted or exited runner | cleanup | may resolve: authority alone, and a stale epoch is allowed |
  | `fleet.rs` `follow`, running | inspect | may resolve: authority alone, current epoch only |
  | `fleet.rs` `finish`, uncertain with `RunnerStarted` | cleanup | may resolve: authority alone, and a stale epoch is allowed. Tests #1 to #4, #6 and #9. |

- **Sweep (AC8): every reader of `authority_expires_at`, with its verdict.**

  | Reader | Verdict |
  |---|---|
  | `admission.rs` `candidates` (`h.authority_expires_at` columns and checks) | may take new work: the rule is added (tests #5 and #7) |
  | `admission.rs` `diagnose` (`online`) | may take new work: new `settled` step, `uncertain_placements` (tests #5 and #7) |
  | `targets.rs` `fleet_authorized_backends!` (via `machine_ready`, `machine_available`, `Room::load`) | may take new work: the rule is in the macro, so `Room::load` gets it too (test #7, and #1 and #6 through `machine_ready`) |
  | `fleet_platform_eligible!` (queue ownership, via `pool_platforms!`) | may take new work: the rule is included (tests #11 to #13) |
  | `placement.rs` `host_has_authority` | may take new work: the rule is added (tests #8 and #10) |
  | `placement.rs` `issue_command` | authority for every kind, plus the rule for start and prepare (tests #8 and #9) |
  | `registry/commands.rs` `poll_commands` | may resolve. No kind filter (ruling 15). A start or prepare issued before its placement's host went uncertain is still delivered within its deadline, as it was until the next 30 s inventory refresh before. |
  | `registry/output.rs` `authorize_output` | may resolve (runner output upload) |
  | `registry/handshake.rs` liveness (`:172-188`) | may resolve (session liveness, not work) |
  | `registry/inventory.rs` `work_authority` | the grant itself; `reconciled()` no longer withholds it for uncertain placements |
  | Writers that clear it: `handshake.rs:307,495`, `registry/mod.rs:591,925,2023`, `retire.rs`, `delete.rs` | unchanged |
  | Agent side: `protocol/agent.rs` `validate_against`, `supervisor.rs` poll gate, `HeartbeatResponse.work_authority_expires_at` | unchanged (no protocol, poll or agent change) |
  | `gridops-api/src/webhooks.rs` `scale_for_queued_job` | no ownership rule of its own (#310 ruling 2). It sizes each pool by `assigned_queued_jobs`, the extended ownership rule (`webhooks.rs:909`). An ineligible pool sees no owned job there and stops; the reconciler's owned-job scale-up covers the pool that now owns the job. |
  | `pool_blocked_hosts` (reads `state='uncertain'` directly, not authority) | unchanged; still lists the held machines in the pool queue |

## Deviations from spec / wireframe

- **Design 6:** the remedy touched `UNDELIVERABLE`'s epoch test, a server-side delivery sweep: "row epoch or sealed epoch is current" replaces "row epoch is current". This is not a protocol, poll-filter or agent change, and the brief's "no poll change" means a kind filter on the poll (ruling 15). Only a stale-epoch cleanup has a row epoch that isn't current and a sealed epoch that is, so behaviour is unchanged for every other command. A should confirm this reading.
- Otherwise none. No wireframe applies (no new screen).

## Tier 1 self-check (incl. tests now GREEN)

Every command ran under the build env and the process guard.

- `cargo fmt --all -- --check`: exit 0.
- `cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl`: exit 0.
- T's new tests, all GREEN:
  - `cargo test -p gridops-core --locked --test fleet_queue_eligibility`: 3 passed (#11 to #13).
  - `cargo test -p gridops-core --locked --lib`: 442 passed, 1 failed, 1 ignored. The failure is `classifier_cache_contract_tests::classifying_inside_a_gitlab_write_transaction_holds_the_lock_briefly`, the timing check T recorded as load-sensitive; run alone, it passed. The new admission tests #7 and #8 pass.
  - `cargo test -p gridops-reconciler --locked`: 176 passed, 0 failed (#9 and #10 included).
  - `cargo test -p gridops-api --locked --test fleet_http -- uncertain::`: 6 passed (#1 to #6).
  - The full `fleet_http` run: 164 passed and 2 failed. The two were #6, before the design-6 fix (now passing), and `release_preflight::the_release_preflight_fails_a_token_that_cannot_operate_without_operating` ("database error"), which passed alone. It is unrelated to this change (it runs no fleet command path).
- Full workspace, `cargo test --workspace --locked --no-fail-fast`: every test binary passes except four tests in three binaries (and one load flake):
  - `gridops-core --test fleet_schema`: `the_0048_rebuild_keeps_every_target_and_reference` and `gitlab_upgrade_from_0046_keeps_the_fleet_graph_and_every_reference`. Both are test-only; see "Tests that look wrong".
  - `gridops-core --test gitlab_pool_fleet`: `a_pool_with_github_and_gitlab_jobs_counts_both_and_lists_only_github_jobs` and `a_spare_runner_registered_to_a_github_repository_does_not_cover_a_gitlab_job`. Both encode the pre-#316 ownership rule; see "Tests that look wrong".
  - `gridops-core --lib`: `query_plan_tests::a_long_history_changes_nothing_poll_cancels_or_delivers` failed against my first `UNDELIVERABLE` change, which used the sealed epoch alone. I narrowed the rule as described above. It now passes, along with all of `fleet::registry` (117 passed).
  - `fleet_http`: `release_preflight::…` and `gridops-api` `fleet::health::tests::concurrent_misses_on_every_window_share_one_live_reading` failed once each under full-workspace parallel load. Both pass alone (health 3/3), and the full `fleet_http` binary re-run passed 166/166. Neither touches the changed paths: health uses a fake source and a 200 ms sleep.
- After the final edit: `cargo fmt --check` exit 0, clippy exit 0, `fleet_http` 166/166, `fleet_queue_eligibility` 3/3, core `fleet::registry` 117/117.
- `npm run lint`: exit 0. `npm test`: 74 files, 764 tests passed. The worktree had no `node_modules`, so I ran `npm ci --ignore-scripts` first. `/node_modules` is gitignored.
- `npm run typecheck` was not part of AC10. It fails only on `src/routes/settings*.tsx` route-id types, because the route tree `vite build` generates is absent. None of my files are involved.

## Evidence appendix

`docs/handoffs/0316-authority-deadlock/evidence.md` covers:
- cleanup `Cleaned`, then `release`;
- the docker helper's `cleaned` for a missing container;
- the agent's ownership match by journal identity;
- the journal lookup by (placement, generation);
- `validate_binding`'s epoch check;
- the `host_commands` epoch FK;
- `NEXT_DELIVERY` having no epoch test;
- `finish`'s `RunnerStarted` precondition;
- the webhook's use of `assigned_queued_jobs`.

## Tests that look wrong (for T)

No test was edited. Four existing tests fail because this change deliberately alters what they pin. Each needs a test change and no production change.

1. **`crates/gridops-core/tests/fleet_schema.rs`: `the_0048_rebuild_keeps_every_target_and_reference` and `gitlab_upgrade_from_0046_keeps_the_fleet_graph_and_every_reference`** fail at `fleet_schema.rs:443`: "fleet_hosts: added columns; left: [("refused_command_count", "INTEGER")] right: []". Migration 0055 appends `fleet_hosts.refused_command_count INTEGER NOT NULL DEFAULT 0` (T's choice 2).
   - The fix: add `("fleet_hosts", &[("refused_command_count", "INTEGER", Some(0))])` to the added-columns lists those two tests use (`FLEET_ADDED_COLUMNS`, and the inline list near `fleet_schema.rs:1477`), the way #310's T-red added `choose_first`/`choose_last`.
   - Check whether the per-migration DDL list near `fleet_schema.rs:195-214` also needs `"refused_command_count INTEGER NOT NULL DEFAULT 0"` under a `fleet_hosts` entry.
2. **`crates/gridops-core/tests/gitlab_pool_fleet.rs`: `a_pool_with_github_and_gitlab_jobs_counts_both_and_lists_only_github_jobs` (`:491`) and `a_spare_runner_registered_to_a_github_repository_does_not_cover_a_gitlab_job` (`:598`)** expect `assigned_queued_jobs("gh-pool") == 2`, and now get 1.
   - In the fixture, `gh-pool` is a fleet pool with the default `Placement::Machines`, so it has no built-in-host platform. The fixture enrolls no machines. `gl-pool` (built-in Docker, linked to the same GitLab connection) is the other candidate for the pending GitLab job.
   - Under #316 design 4 (AC5), a pool with no eligible host passes the job on, so `gl-pool` now owns the GitLab job. That is the intended behaviour; the tests pin the amplifier.
   - Suggested fix, which keeps the tests' #181 intent ("a pool counts both its GitHub and its GitLab job"): give `gh-pool`'s platform an eligible machine in the fixture. That means an approved, active, online machine with authority, a ready backend of the platform and a grant for its targets, like `fleet_queue_eligibility.rs`'s `machine()`. Alternatively, unlink `gl-pool` from `conn-project` in those two tests.

## Known issues

- An uncertain placement with no confirmed start isn't cleaned automatically; see design 1 above. The admin repair covers it.
- A `running` placement left on an earlier epoch (the machine recovered while it ran) gets its per-pass inspect refused with `StaleEpoch`. That refusal is logged and counted each pass. It used to be refused silently, so this is visibility, not new stranding. Its cleanup still reaches it once its runner row is deleted or failed.
- On a host with no authority, `refused_command_count` grows by one per pass while `finish` retries the cleanup. Ruling 16 accepted this.
- The fake fleet-health source (`fleet_health/fake.rs`) and the fixtures generated from it keep the old `uncertain` detail text. They are demo data and weren't regenerated.
- Scope cap: this touches more than 6 files across core, reconciler, API, UI and docs. I did not split it. A passed one design, T's RED suite spans every one of those surfaces, and splitting would have left RED tests with no owner.

## Files changed

- migrations/0055_fleet_host_refused_commands.sql (new)
- crates/gridops-core/src/fleet/targets.rs
- crates/gridops-core/src/fleet/registry/queries.rs
- crates/gridops-core/src/fleet/registry/unconfirmed.rs
- crates/gridops-core/src/fleet/registry/inventory.rs
- crates/gridops-core/src/fleet/registry/commands.rs
- crates/gridops-core/src/fleet/placement.rs
- crates/gridops-core/src/fleet/admission.rs
- crates/gridops-core/src/autoscaling.rs
- crates/gridops-reconciler/src/fleet.rs
- crates/gridops-api/src/fleet/health_live.rs
- src/features/fleet/fleet-profile-section.tsx
- docs/fleet-agent.md
- docs/fleet-automation.md
- docs/handoffs/0316-authority-deadlock/handoff-F.md, evidence.md (new), decisions.md (appended)
