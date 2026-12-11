# Handoff-T-red: Phase 4 - Start commands starve behind slow prepares (#318)

**Date:** 2026-12-11
**Branch:** fix/318-start-starvation (head 5d2b6c5 = eede8ba + brief + A PASS)
**Brief / wireframe reviewed:** docs/handoffs/0318-start-starvation/brief.md, docs/handoffs/0318-start-starvation/handoff-A.md (no wireframe: no new screen)

## A precondition

Confirmed: A returned PASS on the plan (Phase 3), with seven warn findings. Findings 2 to 7 are the brief's missing rulings, and the tests follow them:

- **Delivery order:** in place.
- **Start:** a reconciler worker owns the step.
- **Cap:** an admission refusal, set per host through the budget seam.
- **Pull check:** through `docker()`.
- **Visibility:** a `fleet.command.*` event and a live concern.

Finding 1 (#316 not merged) does not block RED. The tests are written against master as it is (eede8ba).

## Contracts the tests name (F implements these)

The brief left these open; the tests have to name something, so they pin A's rulings:

1. **Delivery order:** `NEXT_DELIVERY` orders by earliest deadline, then queue position. The #179 plan test must stay green (checked: with `ORDER BY c.deadline_at,c.cursor` it does).
2. **Start worker (A finding 3):**
   - `fleet::start_prepared(app: &Reconciler) -> Result<()>` is the one step: it registers every `registering` placement's runner and issues its start.
   - `fleet::start_worker(app: Reconciler)` is an async loop that runs that step on its own short schedule; `main` spawns it.
   - A start goes out within 5 s of its prepare's result, with no pass in between.
   - When the step and `fleet::tick` run at once on the same placement, the runner is registered upstream once and gets one start.
   - Either keep `tick` out of the step or have both go through one in-process claim. **Prefer the claim:** many existing reconciler tests (`Fleet::registered`, `registration_cap_tests`, the GitLab lifecycle tests) expect a pass to issue the start. If `tick` stops issuing starts, tell T and T will repair those tests at GREEN.
3. **Prepare cap (A finding 4), per machine through the budget seam:**
   - `PUT /api/v1/fleet/hosts/{id}/budget` accepts `maxPendingPrepares`, alone or with the other figures. The receipt returns it as `budget.maxPendingPrepares`, and `0` is a 400.
   - A runner refused for the cap stays queued with reason code `machines_busy_preparing`.
   - It is placed once a placement on the machine has finished its prepare and had its start issued. The test allows either counting rule (`preparing` only, or `preparing` and `registering`).
   - The web client's `setHostBudget` sends `maxPendingPrepares` (an integer of at least 1) and accepts it back. Its strict schemas reject it today.
4. **Default cap:** F chooses it. The lossy-host end-to-end test (test 7) runs with the default and must pass. That test's prepares outlast a start. If another prepare is already queued when one finishes, the agent takes it before the start is issued, and the start expires. So the default has to prevent that, either way:
   - an effective cap of 1 that counts prepared-but-unstarted placements;
   - or a delivery rule that holds prepares back while a start is due.
   See "Ready for F" for which existing tests a small default affects.
5. **Pull (A finding 5):**
   - No `docker pull` when the local image's `RepoDigests` digest equals the registry's.
   - A pull when the registry's digest differs.
   - With the registry unreachable and the image here, the prepare succeeds within 30 s.
   - An image pinned by digest that is here is never pulled.
   The stand-in answers `docker image inspect` with any of the usual `RepoDigests`/`.Id` templates, the registry digest through `docker manifest inspect -v` or `docker buildx imagetools inspect` (default output, `{{json .Manifest}}` or a `Digest` template), and `pull`. Any other call goes to `unsupported` and is printed when a test fails.
6. **Visibility (A finding 6):**
   - Every pending command cancelled because its deadline is within the delivery margin writes one `fleet_events` row on its host. Its kind is `fleet.command.undelivered` and its detail carries `{"kind": "<command kind>"}`; other detail fields are allowed.
   - A delivered command that went uncertain writes no such row.
   - Fleet health raises a concern keyed `undelivered-commands:<host id>`, with subject `Host`. Its title gives the last hour's count, and its detail names the kinds (it must contain "start" and "inspect" in the test's case).

## Tests authored

| # | Test (file › name) | Pins | Tier | Why this tier |
|---|---|---|---|---|
| 1 | `gridops-core` `registry/query_plan_tests.rs` › `a_short_deadline_command_goes_out_before_older_long_deadline_prepares` | AC1, and AC6's per-kind tests. For each short kind the reconciler sends (start 30 s, inspect 25 s, cleanup 55 s), two older pending prepares (20 min) are queued first. The next poll hands out the short command, then the prepares in queue order, then nothing. | integration (real schema, `RegistryService::poll_commands`, which runs `NEXT_DELIVERY` for the poll API) | The poll handler only loops this call. This is the cheapest tier that runs the statement. |
| 2 | same file › `every_command_that_expires_undelivered_is_recorded_on_its_machine_with_its_kind` | Item 6, recording. One expired-undelivered command of each kind (start, prepare, inspect, cleanup) gives exactly four `fleet.command.undelivered` events with those kinds. A delivered inspect past its deadline becomes `uncertain` and records none. | integration | Same fixture, same path (`cancel_undeliverable` inside the poll). |
| 3 | `gridops-api` `fleet/health_live.rs` tests › `commands_that_expired_undelivered_in_the_last_hour_raise_a_concern_on_their_machine` | Item 6, display. The lossy host has three such events in the hour and one older. The concern is `undelivered-commands:<host-i>` with subject the lossy host; its title counts 3 (not 4) and its detail names start and inspect. Only the lossy host has the concern. | integration (seeded fleet, `collect_live`) | The other live concerns are tested here, on the same seed. |
| 4 | `gridops-reconciler` `start_latency_tests.rs` › `a_prepared_runner_is_started_without_waiting_for_the_next_pass` | AC2. With `fleet::start_worker` running and no pass after the prepare's result, the start command exists within 5 s, the placement is `starting`, and GitHub was asked once. | integration (`Fleet::github`, fake GitHub, real registry, the test plays the agent) | The harness the #130 registration tests use, so the latency comes from the worker's own schedule. |
| 5 | same file › `the_start_step_and_a_pass_register_a_prepared_runner_once` | A finding 3's concurrency hazard. With GitHub slowed to 1 s, `join!(fleet::start_prepared, fleet::tick)` on one prepared placement gives one registration and one start command, and the placement is `starting`. | integration | The double mint happens only when both run against the real step. |
| 6 | `gridops-api` `fleet_http/start_starvation.rs` › `a_machine_takes_no_more_unstarted_prepares_than_its_cap_and_the_next_runner_waits` | AC3 and the cap's configuration. The cap is set to 2 through `PUT …/budget` (200, echoed back), and 0 is refused (400). Of three runners submitted while prepares are held, two are placed. The third stays `queued` / `machines_busy_preparing` through three admission rounds. After the first prepare finishes and its start is issued, the third is placed and prepared, so it is not lost. | e2e (API binary, real agent, `FakeDocker`) | It needs the HTTP configuration path, and the real agent holding prepares. |
| 7 | same file › `on_a_machine_whose_prepares_outlast_a_start_every_start_is_delivered` | AC5, the lossy-host scenario, with the default cap. Three runners on one machine; every prepare takes 7.5 s and every start is allowed 7 s. The test plays the reconciler (admission each round, each start issued as soon as its runner is prepared). Results: no command cancelled undelivered, three starts each delivered and succeeded, every runner `running`, and the agent ran prepare/start strictly in turn. | e2e | Only the real agent's one-at-a-time poll loop reproduces the starvation. |
| 8 | `gridops-host-agent` `tests/docker_pull.rs` › `a_prepare_pulls_nothing_when_the_image_here_is_the_registrys` | AC4, first bullet. | integration (`DockerRuntime` against a stand-in `docker` on PATH) | The existing stand-in pattern (`docker_runtime.rs`, `docker_gitlab.rs`). |
| 9 | same › `a_prepare_pulls_a_tag_the_registry_has_moved` | AC4, second bullet: a moved tag is pulled once, and the new image is the one here afterwards. **Guard: green before the fix.** Today every prepare pulls; this keeps a fix from never pulling. | integration | — |
| 10 | same › `with_the_registry_unreachable_the_image_here_serves_within_the_time_limit` | AC4, third bullet. Every registry call hangs and the image is here: the prepare succeeds within 30 s, and the image here is unchanged. | integration | — |
| 11 | same › `an_image_pinned_by_digest_that_is_here_is_never_pulled` | Design item 4: a digest-pinned reference already here is not pulled, even with the registry down. | integration | — |
| 12 | `tests/machine-budget.test.ts` › `setHostBudget` › `PUTs the machine's prepare cap and returns it, refusing one under 1 or fractional (#318)` | The client sends `{maxPendingPrepares: 2}` and accepts a receipt carrying it, and refuses 0 and 1.5 before sending. | unit (fetch stubbed) | It extends the existing `setHostBudget` tests. Without it, a receipt that carries the cap would make the strict client schema reject every budget save. |

**Test support changed (test code only):**

- `fleet_http/placement.rs` `FakeDocker`: added `prepare_millis`, and `hold_prepare` now releases when cleared. Its only other user sets it and never clears it, so nothing changes for it.
- `fleet_http.rs`: the module line for the new file.
- `start_tests.rs` `GitHubRegistrations`: added `delay_millis` (default 0).
- `reconciler/src/main.rs`: the `#[cfg(test)] mod start_latency_tests;` line.
- `query_plan_tests.rs` `History`: split into `open` / `empty` / `new` (`new` is unchanged in effect), plus a `queued` helper.

**Not tested here, on purpose:**

- AC6's sweep table (PR text).
- AC7 docs (S checks them).
- AC8 checks (T-green runs them).
- The `tracing::warn!` line.
- The UI label for `machines_busy_preparing` in `fleet-profile-section.tsx` and the budget form field (U walks both).

A separate HTTP raw-poll test for AC1 was left out:

- the handler adds no ordering of its own;
- a host can hold two older pending prepares only with a cap of 2 or more, so the test could only be built through the new cap API (a setup failure today, not a valid RED) or with hand-built placements and envelopes;
- the agent's real poll path is covered by test 7.

## RED confirmation

All runs used the build-env/process-guard wrapper (target `/home/deploy/.cache/cargo-target-wt-0318-b3a593946c51`).

**Core** (`cargo test -p gridops-core --lib --locked -- query_plan_tests`): 4 passed, 2 failed.

- 1: `assertion left == right failed: start_runner goes first; left: ["first-prepare"] right: ["short-command"]`. The oldest prepare goes out first.
- 2: `assertion left == right failed: one event per command cancelled undelivered, with its kind; left: [] right: ["cleanup", "inspect", "prepare_environment", "start_runner"]`.
- Throwaway check (never staged, reverted): with `ORDER BY c.deadline_at,c.cursor`, test 1 passes and so do `hot_path_command_statements_read_only_open_commands_through_the_poll_index` and `a_long_history_changes_nothing_poll_cancels_or_delivers`.
- Full `gridops-core --lib`: 440 passed, 3 failed. The two above, plus `classifier_cache_contract_tests::classifying_inside_a_gitlab_write_transaction_holds_the_lock_briefly`, a timing test that failed at load average 18 and passed 3 of 3 runs alone. It is unrelated: this change touches nothing it reads.

**API health** (`cargo test -p gridops-api --bins -- health_live::tests`): 14 passed, 1 failed.

- 3: `Error: no undelivered-commands:0f000001-0000-4000-8000-000000000001 concern: []`.

**Reconciler, compile RED** (`cargo test -p gridops-reconciler --bin gridops-reconciler --no-run`): exactly two errors, both items F delivers:

```
error[E0425]: cannot find function `start_worker` in module `fleet`   --> start_latency_tests.rs:47
error[E0425]: cannot find function `start_prepared` in module `fleet` --> start_latency_tests.rs:96
```

While this stands, none of the reconciler bin's tests compile. That is the usual price of a RED over new Rust items (#222). The runtime RED behind it was checked on two throwaway stubs, never staged and reverted:

- **Stub A (today's behaviour):** the step runs every 30 s and `tick` still starts.
  - 4: `Error: no start was issued within 5s of the prepare's result; the placement is registering`.
  - 5: `assertion left == right failed: the runner was registered upstream once; left: 2 right: 1`. This is A's double-mint hazard, reproduced.
- **Stub B:** a 500 ms worker owns the step and `tick` no longer starts. Tests 4 and 5 pass. With it, `cargo clippy -p gridops-reconciler --all-targets` (CI flags) is clean on the test files.

**HTTP** (`cargo test -p gridops-api --test fleet_http -- start_starvation`): 0 passed, 2 failed.

- 6: `assertion left == right failed: the machine's prepare cap is set with its budget: {"code":"invalid_request",…} left: 400 right: 200`. The per-machine cap does not exist.
- 7: `commands expired undelivered: [("start_runner", "507b55c2-…"), ("start_runner", "f637c886-…")]; the agent ran ["prepare_environment", "prepare_environment", "prepare_environment", "start_runner"]`. This is the lossy-host incident: two of three starts expired undelivered behind the prepares queued before them.
- Full `fleet_http`: 160 passed, 2 failed (these two). The `FakeDocker` change regresses nothing.

**Host agent** (`cargo test -p gridops-host-agent --test docker_pull`): 1 passed, 3 failed.

- 8: `Error: nothing to pull, yet it pulled ["registry.example/runner:ci"]`. Docker calls: `pull registry.example/runner:ci`.
- 10: `Error: the prepare took longer than 30s`. The unconditional pull hangs.
- 11: `Error: the prepare took longer than 30s`. It pulls `registry.example/runner@sha256:1111…`.
- 9 passes (guard).
- Throwaway check (never staged, reverted): a digest check through `docker image inspect --format '{{json .RepoDigests}}'` and `docker buildx imagetools inspect --format '{{json .Manifest}}'`, with a 10 s limit, passes all four. The stand-in is answerable.

**Frontend** (`npx vitest run`): 764 passed, 1 failed (73 files of 74 pass).

- 12: `ZodError: unrecognized_keys "maxPendingPrepares"`, at `budgetRequestSchema.parse`.
- `npx tsc --noEmit` errors only on that field (TS2353, `maxPendingPrepares does not exist in type`), at `machine-budget.test.ts` lines 37, 40 and 41.

**Lint and format:**

- `cargo fmt --all` was applied; it changed only these test files.
- `cargo clippy -p gridops-core -p gridops-api -p gridops-host-agent --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` (toolchain 1.98.1) is clean.
- `npx eslint tests/machine-budget.test.ts --max-warnings=0` is clean.

## Ready for F

RED is valid. Each test fails on the behaviour its item adds:

- tests 1 to 3, 6, 7, 8, 10, 11 and 12 fail on an assertion;
- tests 4 and 5 are compile RED on exactly `fleet::start_worker` and `fleet::start_prepared`, with an assertion RED shown behind them.

Test 9 is a guard that passes today. F may implement against these tests.

Notes for F:

- **Do not edit any test.** If one looks wrong, route it back to T.
- **Existing tests a small default cap can break:** many existing tests place several runners on one machine in one go, among them the admission tests in `admission_tests.rs` and, in `fleet_http`, `pools_take_turns_when_work_waits`, `prioritised_repositories_get_the_next_runner_first` and the overview tests. If the default cap queues a runner in one of them, list the failing tests in `handoff-F.md`. T will repair them at GREEN, for example by raising the cap in their fixture. Do not change them yourself.
- **Keep the existing pass-driven reconciler tests green:** prefer one in-process claim shared by `tick` and the start worker (see contract 2).
- **Keep the new live read bounded:** the concern's read should be a bounded read on `fleet_events_host_kind_time_idx` (#179, #253). `health_live.rs` `the_live_path_does_not_read_gitlab_history_or_old_failures` counts the live path's VM steps with 10,000 old `placement_failed` events. It catches a read that walks a host's other events, but not one that walks old `fleet.command.undelivered` events only.
- **Every layer the cap touches,** per A finding 4:
  - the migration;
  - `BudgetChange`/`BudgetFigures`;
  - `BudgetBody`/`BudgetReceipt`;
  - `docs/openapi/gridops-v1.json`;
  - `admin-contracts.ts`;
  - the budget form;
  - the `waitingReason` label for `machines_busy_preparing`;
  - the reason table in `docs/fleet-automation.md`.
- **Docker version on the lossy host:** A finding 5 asks F to record which Docker command the lossy host's Docker supports for the registry digest. The stand-in accepts either.
