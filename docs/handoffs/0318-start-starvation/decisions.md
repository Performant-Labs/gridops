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
  - The API and the reconciler are separate processes, from `compose.yaml` and the separate `main` functions. The deployed topology in production was not checked.
- **Hedged:**
  - Item 4's saving: a `docker pull` of an unchanged tag already fetches only the manifest. Where the lossy host's 9–56 s goes was not measured.
  - Item 3: a capped intent is still subject to `QUEUE_TIMEOUT_MILLIS` (10 min), so AC3's "not lost" depends on prepares clearing within it.
  - The start worker's read of `registering` placements through `placement::placements` (`json_each` IN) is assumed to use `workload_placements_state_idx`. A plan test should pin it.
- **Evidence:**
  - Read in full or in the relevant part: `fleet/registry/commands.rs` (all); `fleet/registry/query_plan_tests.rs` (all); `fleet/admission.rs` (header, `admit_operation`, `diagnose`, `candidates`, `pool_has_capacity`, `insert_admission`, `build_prepare_envelope`); `fleet/start_health.rs`; `fleet/placement.rs` (`placements`, `issue_command`); `fleet/targets.rs` (`machine_ready`); `fleet/registry/mod.rs` (`audit_and_event`).
  - Read in other crates: `gridops-reconciler/src/fleet.rs` (all); `main.rs` (`main`, `run_passes`, `watch_vm_slots`, workers); `tart_lane.rs` (header); `gitlab_poll.rs` (worker); `gridops-api/src/fleet/commands.rs` (all); `health_live.rs` (`collect_live` concerns); `gridops-host-agent/src/client.rs` (poll); `supervisor.rs` (the command loop); `docker.rs` (`prepare`, `docker()`); `tests/docker_runtime.rs` (the stand-in); `gridops-manager/src/main.rs` (`ensure_image`).
  - Searched for: writers of `host_commands` and callers of `issue_command`; every reconciler wake (`notify_one`, `wake`); digest and pull code; readers of `start_deadline_expired`, `start_failures_last_hour` and the admission reason codes; tracing use in core.
  - Checked: #316's state (`gh issue view 316`, `git log` of `fix/316-authority-deadlock`) and its `brief.md`, `handoff-A.md` and `decisions.md` at 75a4419.

## Phase 4 Tester (T, RED) - 2026-12-11T01:33:00+00:00
- **Decided:** RED is valid: 12 tests (handoff-T-red.md).
  - Eleven fail on the behaviour their item adds. Of those, the two reconciler tests are compile RED on exactly `fleet::start_worker` and `fleet::start_prepared`, with an assertion RED shown behind them on a throwaway stub.
  - One test (a moved tag is pulled) is a guard that passes today.
  - Contracts named, following A's rulings:
    - `NEXT_DELIVERY` orders by earliest deadline, then queue position.
    - `fleet::start_worker`/`fleet::start_prepared`: a start within 5 s of the prepare's result, and one registration when the step meets a pass.
    - The cap is set per host through `PUT …/budget` `maxPendingPrepares` (0 → 400); a runner refused for it has reason code `machines_busy_preparing`.
    - The pull is skipped when `RepoDigests` matches the registry's digest; an unreachable registry with the image here serves within 30 s; a digest-pinned image here is never pulled.
    - Visibility is a `fleet.command.undelivered` event with `{"kind"}` and a health concern `undelivered-commands:<host>`.
  - AC1 is pinned at `RegistryService::poll_commands`, the poll API's one call. There is no separate HTTP raw-poll test: with a cap it could be built only through the new cap API (an invalid RED) or with hand-built placements.
  - AC6's starvable kinds (start, inspect, cleanup) each run through the AC1 test.
  - No test for AC6's PR table, AC7's docs, the `tracing::warn!` line, or the UI label and form (S and U).
- **Assumed:**
  - A per-host cap through the budget seam (A's recommendation) rather than per profile. The tests pin it, because they have to name a configuration path.
  - "Prepares that have not yet started" may count `preparing` only, or `preparing` and `registering`. Test 6 passes with either.
  - The lossy-host end-to-end test (prepares 7.5 s, starts allowed 7 s, the test playing the reconciler) stands in for production's 30 s start and 9–56 s prepares.
- **Hedged:**
  - The default cap is F's choice, but test 7 runs with it. Its prepares outlast a start, so the default must stop a second prepare from being queued while a start is due: an effective 1 counting unstarted placements, or a delivery hold. A small default may break existing tests that place several runners on one machine at once; F lists them and T repairs them at GREEN.
  - If `tick` stops issuing starts, the pass-driven reconciler tests need repair at GREEN. A shared claim avoids that.
  - `classifier_cache_contract_tests::classifying_inside_a_gitlab_write_transaction_holds_the_lock_briefly` failed once at load average 18 and passed 3 of 3 alone. It is unrelated to this change.
- **Evidence:**
  - Runs used the build-env/process-guard wrapper:
    - `cargo test -p gridops-core --lib`: 440 passed, 3 failed.
    - `gridops-api --bins health_live::tests`: 14 passed, 1 failed.
    - `gridops-api --test fleet_http`: 160 passed, 2 failed.
    - `gridops-host-agent --test docker_pull`: 1 passed, 3 failed.
    - The reconciler `--no-run` gives exactly two E0425 errors.
    - `npx vitest run`: 764 passed, 1 failed.
    - `tsc` errors only on `maxPendingPrepares`.
  - Throwaway stubs, never staged and reverted:
    - EDF `ORDER BY`: test 1 passes and the #179 plan test stays green.
    - Reconciler stub A fails 4 and 5 (5 with 2 registrations); stub B passes both and is clippy-clean.
    - A docker digest-check stub passes all four pull tests.
  - Lint: `cargo fmt --all` touched only test files; clippy (CI flags) on core, api and host-agent is clean; eslint on the test file is clean.
  - Read: the brief; `handoff-A.md`; `commands.rs`; `query_plan_tests.rs`; registry `tests.rs` (Fixture, `seed_history`); `admission.rs` (`admit_operation`, `candidates`); reconciler `fleet.rs`, `main.rs` and `start_tests.rs` (fake GitHub); `gitlab_lifecycle_tests.rs` (`Fleet`); `registration_cap_tests.rs`; `fleet_http.rs`, `placement.rs`, `start_retry.rs`, `budget.rs`, `inventory.rs` and `recovery.rs`; `health_live.rs`; host-agent `docker.rs` (`prepare`, `docker()`), `docker_runtime.rs` and `docker_gitlab.rs`; `admin-api.ts`, `admin-contracts.ts`, `fleet-profile-section.tsx` and `machine-budget.test.ts`; the `host_commands` and `fleet_events` schemas.

## Phase 6 Feature (F) - 2026-12-11T02:05:00+00:00
- **Decided:** I implemented all six design items against T's RED. All 12 of T's tests are GREEN (handoff-F.md).
  - Delivery: `NEXT_DELIVERY` orders by `c.deadline_at,c.cursor`.
  - Visibility:
    - A pending command cancelled because its deadline came first writes `tracing::warn!` and a `fleet.command.undelivered` event (`COMMAND_UNDELIVERED_EVENT`) with `{kind, placement_id, allowed_ms, elapsed_ms, delivery_margin_ms}`.
    - Fleet health raises `undelivered-commands:<host>`, a warning, from one bounded read on `fleet_events_host_kind_time_idx`.
  - Cap:
    - Migration 0055 adds a nullable `fleet_hosts.max_pending_prepares`.
    - Admission's `busy_preparing` sits beside `domains_fit` and refuses with `machines_busy_preparing`. It counts placements in `preparing` or `registering` against the host's cap or `DEFAULT_MAX_PENDING_PREPARES = 1`.
    - The cap is set through `set_host_budget` / `BudgetBody.maxPendingPrepares` (1 to 64), returned in the receipt and in the host read, and editable in a separate "Runners preparing at once" form.
  - Start:
    - `fleet::start_prepared` is the one step. It runs from the 1 s `fleet::start_worker` (spawned in `main`) and from `tick`.
    - Each placement is claimed in-process (`StartClaim`, a static set of placement ids) and its state is re-read under the claim.
    - Once a start is issued, the step runs `admit_queued`.
  - Pull: `ensure_image` runs through `docker_within`, which `docker()` now wraps.
    - A digest-pinned image already here, or a `RepoDigests` match against `buildx imagetools inspect` (falling back to `manifest inspect -v`), means no pull.
    - A registry silent for 10 s means the local copy is used.
    - Otherwise it pulls, with a 3 min limit when a copy is here to fall back on.
  - The docs, OpenAPI and CHANGELOG are updated.
- **Assumed:**
  - Default 1 rather than a delivery hold: the agent polls right after posting a result (`supervisor.rs:503-511`), so a second queued prepare always wins the race against the start.
  - The reconciler is one process, so an in-process claim is enough. It is a static, not a `Reconciler` field, because six test modules build `Reconciler` by struct literal.
  - Implemented as one unit despite F's scope-cap guideline (21 production files): A passed it as one plan, and T's RED spans every item.
- **Hedged:**
  - The pull saving on the lossy host is unmeasured.
  - Which digest command the lossy host's Docker supports is unverified. Either fallback pulls.
  - A capped runner stays subject to the 10 min queue timeout.
  - The cap's UI field has no wireframe; U should walk it.
- **Evidence:**
  - All runs used the build-env/process-guard wrapper.
  - T's 12 tests pass (core 6/6 query_plan, API health 15/15, reconciler start_latency 2/2, agent docker_pull 4/4, fleet_http start_starvation 2/2, vitest 765/765).
  - Full workspace: 10 expected failures, listed for T:
    - seven place a second runner under the default cap;
    - one pins the old starvation (`recovery::a_start_queued_behind_a_slow_one_expires_before_reaching_the_machine`);
    - two are `fleet_schema` added-column lists.
  - Every reconciler and host-agent test passes.
  - clippy (CI flags), `cargo fmt`, `npm run lint` and `tsc` are clean.
  - Source facts are in evidence.md.

## A (Phase 7, anti-duplication gate)

- **Verdict:** PASS. F extended `NEXT_DELIVERY`, `cancel_undeliverable` / `audit_and_event`, `admit_operation`, `set_host_budget`, `collect_live`, the reconciler worker pattern and `docker()`, and added no parallel path.
- **Warns, no action required:** `StartClaim` is a keyed static claim beside `TartClaim` (a different shape, with no reusable keyed claim existing); `undelivered_since` is a separate read from `start_failures_since` because it reads another event kind; `PendingPreparesForm` is a separate form but uses the same budget endpoint.
- **Handoff:** `handoff-A-dup.md`.

## F (Phase 5, S rework: start retry wait)

- **Decided:**
  - `start_worker` leaves a placement whose last register-and-start attempt failed for `START_RETRY_INTERVAL` (15 s), noted per placement in an in-process `RefusedStarts` map beside `StartClaim`. The first attempt stays immediate (AC2).
  - The pass runs the same step without the wait (`AfterRefusal::RetryNow`), as S asked ("each pass keeps retrying as before"), and its failures also restart the worker's wait.
  - A note is cleared when the placement leaves `registering` (checked after the attempt, and by pruning to the step's `registering` read on every run) or when an attempt does not fail.
  - `docs/fleet-api.md` now gives the real retry cadence; `docs/design/fleet-health.md` lists the `undelivered-commands:<host>` concern; the CHANGELOG entry names the wait.
- **Assumed:**
  - 15 s, not the pass's 30 s: a one-off GitHub error is retried within 15 s, and a persistent refusal costs about four calls a minute per placement (worker plus pass), not sixty. With the default prepare cap of 1, a machine has at most one placement `registering`, so the wait cannot starve another start.
  - `start_prepared` (the worker's step, also called directly by T's tests) keeps the wait; only `tick` skips it.
  - Only an `Err` from `register_and_start` starts the wait. An `Ok` with no start (no work authority) made no upstream call. GitLab's failed registration abandons the placement, so it is never retried here.
- **Hedged:** the test S asked for (bounded call count while refused, start once cleared, in `start_latency_tests.rs`) is T's to write; F writes no tests.
- **Evidence:** reconciler suite 176/176 passing; clippy (CI flags) and `cargo fmt --check` clean. Source facts in evidence.md.

## T (Phase 7, S rework round)

- **Decided:** wrote the test S's finding 1 asked for: two tests in `start_latency_tests.rs` (bounded asks while GitHub refuses and the pass still starts at once when it clears; the worker's step retries after `START_RETRY_INTERVAL`). Both fail with the wait disabled.
- **Assumed:** a real 15.5 s sleep is acceptable for the second test, since the HTTP and sqlx stand-ins do not run on a paused tokio clock and the test runs in parallel with the suite.
- **Hedged:** the first test asserts `asked <= first + 5`, not equality, because `RefusedStarts::keep_only` prunes a process-wide map by one database's read, so another test's step can wipe a note in the shared test binary (one flake seen). Production has one database, so I treated this as a test-isolation matter, not a blocker, and noted it as advisory for F.
- **Evidence:** `cargo test -p gridops-reconciler --locked` 178/178 twice after the fix, clippy and fmt clean, mutation check (wait disabled) failed both new tests, production file restored.

## A (Phase 7, anti-duplication gate, S rework round)

- **Verdict:** PASS. The rework extends the one start step (`start_prepared` now wraps `start_registering`, which `tick` also calls) and adds `RefusedStarts` beside `StartClaim`; no parallel path.
- **Warns, no action required:** `REFUSED` is a second keyed process-wide static beside `STARTING` (different lifetime, same accepted pattern; DB-backed retry timers elsewhere are for restart-surviving work); the shared-process prune effect is test-only; one test doc comment is badly wrapped.
- **Handoff:** `handoff-A-dup.md`.
