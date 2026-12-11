# Handoff-F: Phase 6 - Start commands starve behind slow prepares (#318)

**Date:** 2026-12-11
**Branch:** fix/318-start-starvation (on 86fe80f, T-red)
**Issue:** #318

## What was done

The work follows A's rulings (findings 2 to 7) and T's contracts 1 to 6.

**Item 1: delivery order**
- `crates/gridops-core/src/fleet/registry/commands.rs`:
  - `NEXT_DELIVERY` now orders by `c.deadline_at,c.cursor`. Its doc comments, and `poll_commands`' doc comment, no longer say "oldest".

**Item 6: visibility**
- `commands.rs`, `cancel_undeliverable`:
  - Applies to every pending command it cancels because its deadline is within the delivery margin.
  - Each one now writes a `tracing::warn!` with the host, command, kind, placement, `allowed_ms` and `elapsed_ms`.
  - Each one is recorded through `audit_and_event` as `fleet.command.undelivered`. The detail is `{kind, placement_id, allowed_ms, elapsed_ms, delivery_margin_ms}`.
  - The event name is the new `pub const COMMAND_UNDELIVERED_EVENT`, re-exported from `registry/mod.rs`.
- `crates/gridops-api/src/fleet/health_live.rs`:
  - New per-host concern `undelivered-commands:<host>`: a warning with subject `Host`.
  - Title: "`<name>`: N command(s) expired before delivery in the last hour".
  - Detail: the count by kind (start, prepare, inspect, …).
  - It is built by `undelivered_since`, one bounded read on `fleet_events_host_kind_time_idx`, as `start_failures_since` reads.
  - The module doc lists the new read.

**Item 3: prepare cap**
- `migrations/0055_host_max_pending_prepares.sql`: a nullable `fleet_hosts.max_pending_prepares`, `CHECK (... >= 1)`. NULL means the default applies.
- `crates/gridops-core/src/fleet/admission.rs`:
  - New `pub const DEFAULT_MAX_PENDING_PREPARES: i64 = 1`, with its reasoning.
  - New `busy_preparing`, checked in `admit_operation`'s candidate loop right after `domains_fit`. A refused runner stays queued with reason `machines_busy_preparing`.
  - The check counts the host's placements in `preparing` or `registering` through `workload_placements_host_idx`, against the host's own cap or the default.
- `crates/gridops-core/src/fleet/registry/mod.rs`:
  - `BudgetFigures` gains `max_pending_prepares`, the cap in force. `BudgetChange` gains `max_pending_prepares: Option<u64>`.
  - `set_host_budget` accepts the cap alone or with the other figures and refuses anything outside 1 to 64 (`MAX_PENDING_PREPARES_LIMIT`). It writes `fleet_hosts`, and the `fleet.host.budget_changed` event's before and after now carry the cap.
- `crates/gridops-api/src/fleet/enrollment.rs`: `BudgetBody` gains `maxPendingPrepares`. A value of 0 gets a 400 from the core's `InvalidRequest`.
- The host read:
  - `crates/gridops-core/src/fleet/protocol/query.rs` adds `HostReadV1::Host.max_pending_prepares` as an `Option` with `#[serde(default, skip_serializing_if)]`, so `fleet_query_contracts`' fixture round trip still holds.
  - `crates/gridops-core/src/fleet/registry/queries.rs` fills it with the cap in force.

**Item 2: start latency**
- `crates/gridops-reconciler/src/fleet.rs`:
  - New `start_prepared(app)`, the one step: it registers the runner of every `registering` placement upstream and issues its start, or expires it. The old loop body moved here unchanged.
  - Each placement is claimed in-process (`StartClaim` over a static set of placement ids) and its state is re-read under the claim.
  - When any placement left `registering`, the step runs `admit_queued` so the next capped runner is placed at once.
  - New `start_worker(app)` runs the step every `START_WORKER_INTERVAL` (1 s).
  - `tick` now calls `start_prepared` in place of the old loop.
- `crates/gridops-reconciler/src/main.rs`: spawns `fleet::start_worker` beside the other workers.

**Item 4: pull skipping**
- `crates/gridops-host-agent/src/docker.rs`:
  - `prepare` calls the new `ensure_image`:
    - a digest-pinned image already here is used as it is;
    - otherwise `RepoDigests` (`docker image inspect --format '{{json .RepoDigests}}'`) is compared with the registry's digest: `docker buildx imagetools inspect --format '{{json .Manifest}}'`, or `docker manifest inspect -v` when buildx fails for a reason other than the time limit;
    - when they match, there is no pull;
    - when the registry gives no answer within `REGISTRY_CHECK_LIMIT` (10 s), the copy here serves;
    - otherwise it pulls, within `PULL_WITH_FALLBACK_LIMIT` (3 min) when a copy is here to fall back on, or 10 min when none is.
  - New `docker_within(limit, args)`. `docker(args)` is now a thin wrapper over it with the old 10-minute limit.

**UI**
- `src/features/fleet/admin-contracts.ts`:
  - `budgetRequestSchema` accepts `maxPendingPrepares`, an integer from 1 to 64.
  - `budgetResultSchema` accepts it as optional.
  - New `MAX_PENDING_PREPARES_LIMIT`.
- `src/features/fleet/query-contracts.ts`: the host read accepts an optional `maxPendingPrepares`.
- `src/features/fleet/machine-budget.ts`: new `pendingPreparesRequest(current, text)`.
- `src/features/fleet/machine-budget-section.tsx`: a separate small form in the Budget section, "Runners preparing at once" (`data-testid="pending-prepares-form"`, input `#budget-pending-prepares`). It is shown only when the host read carries the cap.
- `src/routes/_app/fleet.machines.$hostId.tsx`: passes `host.maxPendingPrepares` to the section.
- `src/features/fleet/fleet-profile-section.tsx`: adds the `waitingReason` label for `machines_busy_preparing`.

**Docs (AC7)**
- `docs/fleet-agent.md`: new section "How a machine takes its work", covering the delivery order, runners preparing at once, start latency, when the image is pulled, and the undelivered event and concern.
- `docs/fleet-api.md`: the delivery order, the cap, the queue reason and the event's detail fields. The start retry is now "about every second".
- `docs/fleet-automation.md`: the `machines_busy_preparing` row, and `maxPendingPrepares` in the budget example.
- `docs/openapi/gridops-v1.json`:
  - `BudgetRequest` and `BudgetResponse` carry `maxPendingPrepares`.
  - The budget endpoint's description covers the cap.
  - The host detail carries `maxPendingPrepares`.
- `CHANGELOG.md`: an Upgrading entry for migration 0055 and a Fixed entry.

## Design decisions

- **Default cap 1, counting `preparing` and `registering`.**
  - Contract 4 left the default to me, with two options: an effective cap of 1 that counts prepared-but-unstarted runners, or a delivery hold on prepares while a start is due.
  - I chose the cap at 1, because the agent posts a prepare's result and polls again at once (evidence: `supervisor.rs:503-511`). Any second prepare already queued is therefore taken before the reconciler can issue the start, however fast the start worker is.
  - Rejected, the delivery hold: holding prepares while any placement is `registering` puts a second rule into `NEXT_DELIVERY`, the #179 hot path. It also ties every prepare on the machine to upstream registration, which a GitHub outage can hold for up to 10 minutes.
  - Throughput is kept by having the start step run admission as soon as a start is issued. The next runner is then placed within about a second, and its prepare follows the start (earliest deadline first). Because the agent is serial anyway, a capped machine loses little time.
- **The cap is configured per host through the budget seam**, as A recommended. A profile setting would have bumped the profile revision and cancelled queued intents (`stale_profile_revision`), and the limit belongs to the machine (its link and its serial agent), not to the pool.
- **The claim is a process-wide static set keyed by placement id, not a `Reconciler` field.** Six test modules build `Reconciler` with struct literals, so a new field would break test files I may not edit. The reconciler runs as one process, and placement ids are unique, so parallel tests never share a key.
- **`tick` still runs the start step**, under the same claim (T's "prefer the claim"). Every existing pass-driven reconciler test stays green (see Tier 1).
- **Undelivered events cover expiry only, not a lost session.**
  - An event is recorded for a pending command whose deadline came within the margin, whatever else is true of it.
  - A pending command cancelled only because its session ended or its epoch moved is not starvation, so it records none.
  - A delivered command that went uncertain records none either, as test 2 requires.
- **The concern is a warning and needs no threshold**: any expired-undelivered command in the hour raises it. A single one is already the starvation signal (item 6: "before it stalls CI"). I added no `HostLiveStats` field, following A finding 6.
- **Registry digest command.**
  - The pull check tries buildx imagetools first. Its `.Manifest` digest is the tag's top-level digest (an index for multi-platform tags), which is what `RepoDigests` holds after a pull.
  - `docker manifest inspect -v` is the fallback. For a multi-platform tag it returns a list, which gives no digest to compare, so the prepare pulls, as it always has.
  - Only a time-limit expiry counts as "registry unreachable". Any other failure pulls, with the local copy as fallback.
- **The cap's UI is a separate form, not a fourth field in `BudgetForm`.** `tests/machine-budget.test.ts` pins `budgetDraft(...)` to exactly `{cores, memoryGb, diskGb}`, and the cap has nothing to do with the CPU, memory and disk conversion.

## Reuse / extend-vs-new

Every item extends the object A named:

- `NEXT_DELIVERY` was changed in place.
- `cancel_undeliverable` writes through `audit_and_event`, like `settle_unreceived`.
- The concern sits beside `start-failures` in `collect_live`.
- The cap is a per-candidate refusal beside `domains_fit`, configured through `set_host_budget` / `BudgetBody`.
- The start worker follows the reconciler's existing worker pattern (`github_sync_worker`, `gitlab_poll::worker`).
- The pull check runs through the module's own `docker()` seam, now `docker_within`, with no HTTP registry client.

No parallel path was added. The new objects are:

- `StartClaim`, the in-process claim A asked for.
- `busy_preparing`, one SQL check.
- `PendingPreparesForm`, needed because the existing form's draft shape is pinned by tests.

## Architecture notes for A

- **Layers touched:**
  - core: delivery, admission, budget service, host read DTO;
  - API: budget body, health concern;
  - reconciler: a new spawned worker;
  - host agent: the prepare's pull;
  - web: contracts and the budget section;
  - a migration.
- **Dependencies:** no new crate or npm dependency. Core already depended on `tracing`.
- **Contract changes, all additive:**
  - `PUT /fleet/hosts/{id}/budget` accepts `maxPendingPrepares`, and the receipt's `budget` always carries it.
  - The host detail read carries an optional `maxPendingPrepares`.
  - New event kind `fleet.command.undelivered`.
  - New queue reason `machines_busy_preparing`.
  - New concern key prefix `undelivered-commands:`.
- **Dependency direction unchanged.** `registry` reads `crate::fleet::admission::DEFAULT_MAX_PENDING_PREPARES` (sibling modules in `fleet`).
- **The start step is no longer pass-only.** `start_prepared` now runs concurrently with `tick` and is serialised per placement by the claim. It also calls `admit_queued`, which already ran from both `tick` and `provision`.
- **Coexistence with #316** (A finding 1): this touches the shared seams `NEXT_DELIVERY`, admission's candidate loop, `tick`'s registering loop (moved into `start_prepared`) and `health_live.rs`. If #316 lands second, its filtered delivery should use `ORDER BY c.deadline_at,c.cursor`, and any change it makes to the start step belongs in `start_prepared`.

## Deviations from spec / wireframe

- **Item 2's two options**: per A finding 3, the start is issued neither in the result handler nor by waking the whole pass. It comes from a 1 s worker, which meets AC2: under 5 s, with no pass in between.
- **Item 3, "configurable per host or profile"**: the cap is per host only.
- **The UI field** has no approved wireframe (none for this story). U should walk it.

## Tier 1 self-check (incl. tests now GREEN)

Every command ran through the build-env/process-guard wrapper. The target was `/home/deploy/.cache/cargo-target-wt-0318-b3a593946c51`.

**T's authored tests: all 12 GREEN.**

```
cargo test -p gridops-core --lib -- query_plan_tests
  a_short_deadline_command_goes_out_before_older_long_deadline_prepares ... ok
  every_command_that_expires_undelivered_is_recorded_on_its_machine_with_its_kind ... ok
  hot_path_command_statements_read_only_open_commands_through_the_poll_index ... ok
  a_long_history_changes_nothing_poll_cancels_or_delivers ... ok
  test result: ok. 6 passed; 0 failed
cargo test -p gridops-api --bins -- health_live::tests
  test result: ok. 15 passed; 0 failed; 1 ignored   (incl. commands_that_expired_undelivered_..., the_live_path_does_not_read_...)
cargo test -p gridops-reconciler --bin gridops-reconciler -- start_latency_tests
  a_prepared_runner_is_started_without_waiting_for_the_next_pass ... ok
  the_start_step_and_a_pass_register_a_prepared_runner_once ... ok
cargo test -p gridops-host-agent --test docker_pull
  4 passed; 0 failed (finished in 10.02s)
cargo test -p gridops-api --test fleet_http -- start_starvation
  a_machine_takes_no_more_unstarted_prepares_than_its_cap_and_the_next_runner_waits ... ok
  on_a_machine_whose_prepares_outlast_a_start_every_start_is_delivered ... ok
npm test: Test Files 74 passed (74); Tests 765 passed (765)   (incl. machine-budget.test.ts #318 case)
```

**Full workspace** (`cargo test --workspace --locked --no-fail-fast`):

- Every reconciler test passes, including `Fleet::registered`, `registration_cap_tests` and the GitLab lifecycle tests.
- Every host-agent test passes.
- 10 existing tests fail, all expected, and all listed under "Tests that look wrong" below:
  - `fleet_http`: 156 passed, 6 failed;
  - `gridops-core --lib`: 441 passed, 2 failed;
  - `gridops-core --test fleet_schema`: 15 passed, 2 failed.

**Lint and build:**

- `cargo fmt --all` was applied.
- `cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl`: clean (exit 0).
- `npm run lint`: clean (exit 0).
- `npx tsc --noEmit`: clean.
- `cargo build --workspace --all-targets --locked`: clean.

## Evidence appendix

`docs/handoffs/0318-start-starvation/evidence.md`. It covers:

- the 500 ms poll step;
- the agent's one-command poll, and how it posts a result and then polls again;
- `prepare → registering` and `mark_starting`;
- `machine_ready`'s queued-intent rule;
- `QUEUE_TIMEOUT_MILLIS`;
- the `fleet.command.*` → `CommandChanged` mapping;
- `kill_on_drop`.

## Tests that look wrong (for T)

None of T's new tests looks wrong. The existing tests below fail now, as T's handoff predicted. None is a production bug.

**Default cap of 1:** each places a second runner on a machine while the first is still preparing, and is now refused with `machines_busy_preparing`. The fix is to raise the machine's cap in the fixture, for example `UPDATE fleet_hosts SET max_pending_prepares=10` or `PUT …/budget {"maxPendingPrepares": N}`.
- `fleet_http` `budget::a_lowered_budget_stops_new_placements_but_not_running_ones` (budget.rs:336)
- `fleet_http` `placement::a_pool_pinned_to_a_machine_runs_only_there_and_keeps_the_pin` (via `placement.rs:471`, "not admitted: machines_busy_preparing")
- `fleet_http` `placement::abandoning_an_unstarted_placement_records_why_once` (same)
- `fleet_http` `placement::placement_prefers_the_least_needed_machine_then_the_roomiest` (placement.rs:1517: the second runner went to the other machine)
- `fleet_http` `start_retry::a_machine_set_aside_is_reconsidered_after_a_success_or_the_cool_down` (via `placement.rs:471`)
- `gridops-core` `admission_tests::native_and_socket_feature_grants_are_independent` (admission_tests.rs:2032)
- `gridops-core` `admission_tests::terminal_and_cancelled_fix_history_remains_readable_but_new_work_is_rejected` (admission_tests.rs:3131)

**Pins the old starvation:**
- `fleet_http` `recovery::a_start_queued_behind_a_slow_one_expires_before_reaching_the_machine`. It fails on the cap at `placement.rs:471` first. Even with the cap raised, its premise (a start expires behind a slower command queued before it) is what #318 removes for prepares, so it needs rewriting, or a premise that still holds: for example, a start behind a command already running.

**The migration's column list:**
- `gridops-core` `fleet_schema::gitlab_upgrade_from_0046_keeps_the_fleet_graph_and_every_reference` and `fleet_schema::the_0048_rebuild_keeps_every_target_and_reference` (fleet_schema.rs:443, "fleet_hosts: added columns"). Both need `("max_pending_prepares", "INTEGER", None)` in the `fleet_hosts` entry of the added-column lists.

**Suggestions for T** (not failures):
- A plan test pinning the start worker's `registering` read (`placement::placements` through `json_each`) on `workload_placements_state_idx` (A's hedge).
- A test for the receipt and host read carrying the default cap (1) when none is set.

## Known issues

- **Item 4's saving is unmeasured.** I could not measure Io (A's hedge). A `docker pull` of an unchanged tag already fetches only the manifest, so the main bound on a prepare is the 10 s registry limit and the 3 min pull limit with fallback, not the skipped pull itself. With the cap at 1 and earliest-deadline-first delivery, a slow prepare no longer starves a start in any case.
- **Which digest command Io's Docker supports is not verified.** buildx is tried first, then `docker manifest inspect -v`. Where neither gives a comparable digest, the prepare pulls, as it does today.
- **A capped runner can still time out.** It stays queued, and so is subject to `QUEUE_TIMEOUT_MILLIS` (10 min). On a machine whose prepares take about 1 min, a burst of more than about 10 runners can see the last ones given up and replaced by the pool. This is A's hedge, and it is not lost work: the runner is retried.
- **AC6's sweep table is PR text** for O/S. The baseline:

  | Kind | Allowed | Starvable before? | Now |
  |---|---|---|---|
  | `start_runner` | 30 s | yes, behind prepares | delivered first by earliest deadline (test 1) |
  | `inspect` | 25 s | yes | delivered first (test 1) |
  | `cleanup` | 55 s | yes | delivered first (test 1) |
  | `prepare_environment` | 20 min | no, the longest deadline | goes last |

  `stop`, `drain`, `drain_host`, `inspect_host`, `upgrade_agent`, `execute_sandbox`, `sandbox_file` and `sandbox_artifact` have no server writer today, so nothing can queue them. A placement's own order cannot invert: its start is issued only after its prepare succeeded, and its cleanup only with start evidence.
- **Scope cap:** this story touches 21 production files across core, API, reconciler, agent, web and docs, which is past F's ~6-file guideline. I implemented it as one unit rather than proposing a split, because A passed it as one plan and T's RED suite spans every item. Splitting at F would have left a committed RED suite that no single sub-phase could turn GREEN.

## Files changed

- CHANGELOG.md
- crates/gridops-api/src/fleet/enrollment.rs
- crates/gridops-api/src/fleet/health_live.rs (production code only, outside `mod tests`)
- crates/gridops-core/src/fleet/admission.rs
- crates/gridops-core/src/fleet/protocol/query.rs
- crates/gridops-core/src/fleet/registry/commands.rs
- crates/gridops-core/src/fleet/registry/mod.rs
- crates/gridops-core/src/fleet/registry/queries.rs
- crates/gridops-host-agent/src/docker.rs
- crates/gridops-reconciler/src/fleet.rs
- crates/gridops-reconciler/src/main.rs (the spawn only)
- migrations/0055_host_max_pending_prepares.sql (new)
- docs/fleet-agent.md
- docs/fleet-api.md
- docs/fleet-automation.md
- docs/openapi/gridops-v1.json
- src/features/fleet/admin-contracts.ts
- src/features/fleet/fleet-profile-section.tsx
- src/features/fleet/machine-budget-section.tsx
- src/features/fleet/machine-budget.ts
- src/features/fleet/query-contracts.ts
- src/routes/_app/fleet.machines.$hostId.tsx
