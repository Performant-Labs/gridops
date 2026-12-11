# Handoff-T-green: Phase 7 - Start commands starve behind slow prepares (#318)

**Date:** 2026-12-11
**Branch:** fix/318-start-starvation
**Issue:** #318
**Handoff-F reviewed:** docs/handoffs/0318-start-starvation/handoff-F.md
**Handoff-T-red:** docs/handoffs/0318-start-starvation/handoff-T-red.md

## GREEN confirmation

All 12 Phase-4 tests are GREEN (core `query_plan_tests`, api `health_live::tests`, reconciler `start_latency_tests`, host-agent `docker_pull`, api `fleet_http start_starvation`, web `machine-budget.test.ts`). The full workspace now passes after the test repairs below (`cargo test --workspace --locked --no-fail-fast`, plus the repaired targets re-run: `fleet_http` 162 passed, `fleet_schema` 17 passed, core admission tests 48 passed, reconciler 176 passed). `npm test`: 74 files, 765 tests passed.

Mutation spot-check: changing `NEXT_DELIVERY` back to `ORDER BY c.cursor` makes `a_short_deadline_command_goes_out_before_older_long_deadline_prepares` FAIL; the production file was restored (`git checkout`) and is unchanged.

## Test repairs made by T this phase (tests only, no production code)

F flagged 10 existing tests broken by the default cap of 1 / the new column / the new order. None was a production bug. Repaired:

- `crates/gridops-api/tests/fleet_http/placement.rs`: the shared helper `admitted_placement` sets `fleet_hosts.max_pending_prepares=64` for the machine it places on (those tests place several runners in a row and do not test the cap; `start_starvation.rs` tests it and does not use this helper). Fixes `budget::a_lowered_budget_stops_new_placements_but_not_running_ones`, `placement::a_pool_pinned_to_a_machine_runs_only_there_and_keeps_the_pin`, `placement::abandoning_an_unstarted_placement_records_why_once`, `placement::placement_prefers_the_least_needed_machine_then_the_roomiest`, `start_retry::a_machine_set_aside_is_reconsidered_after_a_success_or_the_cool_down`.
- `crates/gridops-core/src/fleet/admission_tests.rs`: `configure_host` sets `max_pending_prepares=64`. Fixes `native_and_socket_feature_grants_are_independent` and `terminal_and_cancelled_fix_history_remains_readable_but_new_work_is_rejected`.
- `crates/gridops-core/tests/fleet_schema.rs`: 0055's column added to `ADDED_BY_0050` (so the byte-for-byte definition check strips it) and to the 0048 test's and `FLEET_ADDED_COLUMNS`' added-column lists. It is not added to the 0046 `LEGACY` list: `fleet_hosts` does not exist at 0046.
- `crates/gridops-api/tests/fleet_http/recovery.rs`: `a_start_queued_behind_a_slow_one_expires_before_reaching_the_machine` pinned the old oldest-first order. It now gives the running start the earlier deadline (9 s) and the waiting start the later one (9.5 s), so the first is delivered first, the second waits past the 5 s margin behind a command already running, and is cancelled undelivered. Same assertions otherwise (`allowed_ms` is 9_500).
- `crates/gridops-reconciler/src/start_latency_tests.rs` (my own Phase-4 test): flaky, about 1 in 4 runs under load. It saw the `start_runner` command, then read the placement state before `mark_starting` ran. It now waits for the placement to reach `starting` (the start is done only when both have happened), then asserts one command. 6/6 repeat runs pass.
- Observed once: `fleet_health::classifier_cache_contract_tests::classifying_inside_a_gitlab_write_transaction_holds_the_lock_briefly` failed under full-workspace load and passed alone and in the later full run. It is a timing test on code this story does not touch; advisory.

## Tier 1 results

| Check | Result |
|---|---|
| `cargo fmt --all -- --check` | PASS |
| `cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` | PASS |
| `cargo build` (via test/clippy compile) | PASS |
| `cargo test --workspace --locked --no-fail-fast` | PASS after repairs (only failure in the last full run was the flaky test above, fixed and repeated 6/6) |
| `npm test` / `npx tsc --noEmit` / `npm run lint` | PASS / PASS / PASS |
| F's reported commands re-run | Match F, except F reported 2 core-lib failures and a clean reconciler; I saw the reconciler race (test-side) and one load flake. |
| Playwright | Not run: this story adds no e2e spec; U covers the new UI field. |

## Tier 2 results

- Coverage per criterion: PASS (see below).
- Test quality: PASS. Each new test names one behavior; the two reconciler tests and the two `start_starvation` tests are distinct (latency vs claim; cap vs end-to-end default). No redundant test found. The repaired existing tests do not duplicate the cap test.
- Types: no `any` or unwrap-style casts found in the changed files; `max_pending_prepares` validated 1..=64 in core and a DB `CHECK >= 1`.
- Error paths: cap of 0 gets 400 (test 6); undelivered expiry is audited and warned.
- Data integrity: migration 0055 is an additive nullable column with a CHECK; `fleet_schema` upgrade tests pin it. Not reversible by SQL down-migration, consistent with the repo's forward-only migrations.
- Concurrency: the start step and a pass share one in-process claim (test 5).
- Security: the budget endpoint keeps its existing admin auth; no new input path besides a bounded integer.

## Acceptance criteria status

- AC1 (short-deadline commands before long prepares): PASS, core `a_short_deadline_command_goes_out_before_older_long_deadline_prepares` (mutation-checked).
- AC2 (start under 5 s with no pass): PASS, reconciler `a_prepared_runner_is_started_without_waiting_for_the_next_pass`.
- AC3 (cap on in-flight prepares): PASS, `a_machine_takes_no_more_unstarted_prepares_than_its_cap_and_the_next_runner_waits`.
- AC4 (skip needless pulls): PASS, host-agent `docker_pull` (4 tests).
- AC5 (Io scenario end to end): PASS, `on_a_machine_whose_prepares_outlast_a_start_every_start_is_delivered`.
- AC6 (per-kind sweep and visibility): PASS, core test 2 and api `health_live` concern test.
- AC7 (docs): present (`docs/fleet-agent.md`, `fleet-api.md`, `fleet-automation.md`, OpenAPI, CHANGELOG); not test-backed.

## Blocking issues

None.

## Advisory notes

- The default cap of 1 lowers a fast machine's prepare parallelism until an operator raises `maxPendingPrepares`; the CHANGELOG Upgrading entry says so. Worth a line in the PR text.
- Item 4's saving is unmeasured (F's known issue). The new UI field has no wireframe, so U should walk "Runners preparing at once" on a machine's Budget section.
