# Handoff-T-red: Phase 4 - Delete a runner pool in short batches and index the lookups its deletion makes

**Date:** 2026-12-22
**Branch:** issue-402-pool-delete-lock
**Brief / wireframe reviewed:** `docs/handoffs/0402-pool-delete-lock/brief.md`; no wireframe (uiSurface false)

## A precondition

N/A. The run is `single-review`, which has no plan review (A) and no spec audit (S), so there is no
`handoff-A.md`. The points the brief says the plan must settle are F's to settle; the tests pin
behaviour and leave the design open.

## Tests authored

13 tests. All compile against today's public API, so each fails on an assertion.

Core, integration (`crates/gridops-core/tests/pool_delete.rs`): real WAL files opened by
`connect_database_path`, foreign keys on. The cost is measured through SQLite's own hooks: rows deleted
(cascades included) and virtual-machine steps per committed transaction. Only the writer's wait is a time.

| Test | Pins |
|---|---|
| `every_foreign_key_check_of_a_pool_deletion_is_an_index_lookup_of_the_deleted_row` | Required test 1. The foreign keys come from `pragma_foreign_key_list`, cascades followed from the pool row. Fails on a `SCAN`, and on a `SEARCH` only by columns other pools' rows share (`host_id`, `backend_id`, `host_epoch`, `target_id`, `generation`). |
| `deleting_a_small_pool_does_not_read_its_machines_history` | Required tests 2 and 7. Six placements on a machine with 30,000 other events and 30,000 other commands: at most 50,000 steps per transaction. Another pool's rows and the machine's own are untouched. |
| `a_long_history_is_deleted_in_bounded_transactions_with_the_pool_row_last` | At most 2,000 rows per transaction, cascades included. One placement has 2,500 events, so batching by placement alone fails. The pool row is in the last transaction only. |
| `another_connection_keeps_writing_while_a_long_history_is_deleted` | Required test 3. Every write succeeds; longest wait under 1 s (`busy_timeout` is 5 s). |
| `an_interrupted_deletion_keeps_its_progress_and_a_new_one_finishes_it` | Required test 4. Dropped after two batches: progress kept, pool still `deleting` and paused; the second call deletes exactly what was left. |
| `two_deletions_of_one_pool_at_once_both_end_cleanly` | Required test 5, core half: both return `Ok(true)`. |
| `a_workload_that_appears_during_a_deletion_stops_it` | Required test 6: `Ok(false)`, the live workload's rows intact; after it ends, a new call finishes. |
| `a_pool_whose_starts_were_retried_is_deleted` | A defect found while writing the fixtures; see below. |

API, HTTP against the real binary (`crates/gridops-api/tests/fleet_http/pool_delete.rs`). These accept a
synchronous or a background design: they wait for the pool to go.

| Test | Pins |
|---|---|
| `two_delete_requests_at_once_delete_a_pool_left_deleting_once` | Starting the API deletes nothing of a pool left `deleting`. Two requests at once: at least one 2xx, no 5xx, one `runner_pool.deleted` audit event. |
| `a_delete_whose_client_goes_away_can_be_asked_for_again` | A cut-off request keeps its progress, and a later request finishes. Catches an "already being deleted" claim that is never released. |
| `a_pool_being_deleted_cannot_be_put_back_to_work` | `pause`, `resume`, `retry`, `scale` and `reconcile` answer 409 and leave the pool `deleting` and paused. |

Unit, in the modules that own the behaviour:

| Test | Pins |
|---|---|
| `a_pool_being_deleted_gets_no_new_placement` (`crates/gridops-core/src/fleet/admission_tests.rs`) | Admission places nothing for a pool in `deleting`, whatever `paused` says. |
| `a_pass_prunes_agent_logs_in_batches_and_deletes_no_pool` (`crates/gridops-reconciler/src/snapshot_retention_tests.rs`) | The sibling delete: at most `BATCH_SIZE` agent log lines per transaction. The same pass leaves a `deleting` pool and its history alone (no automatic resume). |

"A pool with a live workload before the deletion is refused, nothing deleted" already has a test
(`deleting_a_pool_takes_its_finished_fleet_history_with_it`), so it is not repeated.
The shared fixture is `crates/gridops-core/tests/support/pool_history.rs`.

## RED confirmation

`cargo test -p gridops-core -p gridops-reconciler -p gridops-api --locked --no-fail-fast`, under the run's
build environment and process guard. The 13 new tests fail and no other test does.

- Foreign keys: 8 wide lookups:
  ```
  workload_placements -> adoption_operations(replacement_placement_id): SCAN adoption_operations
  pool_execution_profiles -> adoption_operations(profile_id): SCAN adoption_operations
  workload_placements -> fleet_events(placement_id,host_id,target_id): SEARCH fleet_events USING INDEX fleet_events_host_kind_time_idx (host_id=?)
  workload_placements -> fleet_events(placement_id): SCAN fleet_events
  runner_pools -> gitlab_jobs(pool_id): SCAN gitlab_jobs
  workload_placements -> host_commands(placement_id,host_id,backend_id,host_epoch): SEARCH host_commands USING INDEX host_commands_host_kind_issued_idx (host_id=?)
  runner_pools -> runner_events(pool_id): SCAN runner_events
  profile_ci_targets -> workload_intents(profile_id,target_id): SCAN workload_intents
  ```
- Small pool: `one transaction took 2557800 SQLite steps to delete 132 rows`
- Long history: `one of 1 transactions removed 29508 rows`
- Writer: `of 15 writes during the deletion 5 failed (Some("error returned from database: (code: 5) database is locked")), and the longest took 5.022872148s`
- Interrupted: `the deletion ended (Ok(true)) in 1 transaction(s), so there was no point between batches to interrupt it at`
- Two at once (core): `one deletion ended with Ok(true), the other with Err(... code: 5, message: "database is locked")`
- Workload appears: `the deletion ended (Ok(true)) in 1 transaction(s), without looking for live workloads again`
- Retried starts: `a pool with retried starts could not be deleted: Err(... code: 787, message: "FOREIGN KEY constraint failed")`
- Two requests: `the second request ([200, 200]) did the deletion again`, left 2, right 1
- Client goes away: `the pool and its 25504 rows were deleted in one step, so a cut-off request keeps no progress`
- Put back to work: `("pause", 200, "draining", true), ("resume", 200, "active", false), ("retry", 200, "active", true), ("scale", 200, "paused", true), ("reconcile", 200, "paused", true)`
- Admission: left `(1, 1)`, right `(0, 0)` (admitted, placements)
- Agent logs: `log lines deleted by each transaction, 500 at most: [1501]`

**The core tests can be met.** The 8 core tests passed against a throwaway prototype built outside the worktree
and since removed. Margins there: longest write 36 ms (limit 1 s), 1,100 steps (limit 50,000), 1,000 rows
(limit 2,000), 62 transactions. The other five were not run against a prototype.
`cargo fmt --all` and CI's clippy command on the three crates are clean.

On a much faster machine the two tests that rely on how long the old lock was held (the writer, two at once)
could pass on the old code. The other tests catch the same defect without timing.

## Found while writing the tests

1. **A pool with a retried start cannot be deleted at all today.** `workload_intents.retry_of_placement_id`
   (0041) references a placement, and `delete_pool` deletes placements before intents, so the statement fails
   with `FOREIGN KEY constraint failed` and everything rolls back after the slow deletes have run. This may be
   why the deletion in the issue was rolled back and sent again; that is a guess, not checked. Batches must
   also handle a retry far from the placement it retries.
2. **One wide lookup the issue does not name:** `workload_intents(profile_id,target_id)`, scanned for each
   deleted `profile_ci_targets` row.
3. **The brief is wrong on one detail:** `fleet_agent_logs` does have an index on `received_at`
   (`fleet_agent_logs_received_idx`). Its prune is only unbatched, so it needs no new index. It is also skipped on any pass
   where the runner manager does not answer, because `reconcile` returns early.

## Notes for F

- `delete_pool(&SqlitePool, &str) -> Result<bool, FleetError>` is the contract: it runs to the end, returns
  `true` when the pool is gone (also when another call deleted it) and `false` for a live workload.
- The live-workload check inside each batch reads all the pool's placements as written today. No test bounds
  that; with tens of thousands of them it repeats in every batch, so consider a cheaper form.
- Other code writes `runner_pools.state` without checking for `deleting`: webhook and OAuth handlers in the
  API, and the reconciler for a pool it loaded before the delete request. Only the five actions are tested.
- A new `RetentionTable` variant needs a row in the exhaustive matches of `crates/gridops-core/tests/retention.rs`
  and `snapshot_retention_tests.rs`, which are tests: leave those to T, or prune through `delete_in_batches`.
- Not tested, for the review: the lock time of the index build, the operator docs, `docs/openapi`, rollback.

Sibling deletes, from query plans on an empty migrated database, to post on #402:

- **User deletion** (`DELETE FROM users` when a GitHub authorization is revoked, `crates/gridops-api/src/webhooks.rs`)
  has the same defect: it scans `fleet_events` (`actor_user_id`), `fleet_operations`, `audit_events` and about
  15 smaller lookups, once per deleted user.
- Repository rows are only archived in the code read. Deleting one would scan `agent_runs`, `runners` and
  `fleet_ci_targets`.
- Removing a GitLab or Bitbucket connection scans `runners` (an index scan) and `fleet_ci_targets`.
- `log_streams` and `sessions` retention are unbatched, but indexed by expiry.

## Ready for F

RED is valid. F may implement against these tests.
