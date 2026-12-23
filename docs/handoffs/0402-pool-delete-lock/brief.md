# [fix(fleet): deleting a pool with a long history locks the database for minutes](https://github.com/Performant-Labs/gridops/issues/402)

- Title (Conventional Commit): fix(fleet): delete a runner pool in short batches and index the lookups its deletion makes
- Closes (PR body): #402
- Review-rigor: single-review (the operator's choice, as for #401)
- uiSurface: false
- Branch: issue-402-pool-delete-lock

The issue body and the comment "Root cause, measured" below are copied verbatim and are the acceptance criteria. The cause is proven there with query plans and page counts: build on it, do not re-derive it. The sections after them are the operator's points for the plan, the required tests and the rules; they are acceptance criteria too.

## Issue body (verbatim)

## What happens

Deleting a runner pool that has fleet history can hold SQLite's write lock for minutes. Every other writer then fails after the 5 s `busy_timeout`. Hosts get 503 `DependencyUnavailable` and lose their sessions, the reconciler's passes fail, and no runner starts anywhere on the fleet while jobs queue.

Seen in production on 2026-12-22 (times MST), API at 872975e:

- **6:32:50 PM:** `UPDATE runner_pools SET paused=1,state='deleting'` for one pool.
- **6:35:35 PM:** one statement of that deletion finished after **165.5 s**, with `rows_affected=6`:
  `DELETE FROM fleet_events WHERE placement_id IN (SELECT p.id FROM workload_placements p JOIN workload_intents i ON i.id=p.intent_id WHERE i.pool_id=?1)`
- **6:32 to 6:35 PM:** "database is locked" (code 5) in both the API and the reconciler, up to 18 a minute in the API log. Hosts lost their sessions with 503.
- **6:34:05 to 6:34:52 PM:** three more attempts to mark a pool as deleting failed after about 5 s each.
- **6:38:18 PM:** the same `DELETE FROM fleet_events` ran again, this time in 0.6 s, again with `rows_affected=6`. The same count suggests the first transaction was rolled back and the deletion was sent again.
- **6:38 to at least 6:46 PM:** locked again, 10 to 19 errors a minute in the API log. No later statement of the deletion had been logged as finished, so it was probably inside one (a slow statement is logged only when it ends).

## Cause

`delete_pool` (`crates/gridops-core/src/fleet/targets.rs`) opens one `BEGIN IMMEDIATE` transaction and runs all 13 deletes in it, so the write lock is held from the first to the last.

Likely reasons they are slow, from reading the schema (not confirmed with a query plan):

- `fleet_events.placement_id` has no index, so finding a pool's events may scan the whole table.
- `workload_placements` is referenced by `fleet_events` (twice), `adoption_operations.replacement_placement_id` and others. With `foreign_keys` on, SQLite looks for child rows for each deleted parent; without an index on the child column that is a table scan per placement. That would fit the second, longer lock.
- `capacity_allocations_held_idx` is partial (`state != 'released'`), so it cannot serve finished allocations.

`delete_runner_pool` also does all of this inside the HTTP request, so a client that times out and retries starts it over.

## Wanted

- [ ] Deleting a pool with a production-sized history never holds the write lock long enough for another writer to reach `busy_timeout`: delete in small batches, each its own short transaction, with the pool left in `deleting` until the last one.
- [ ] An interrupted deletion (client gone, API restarted) can be resumed, and keeps the progress it made.
- [ ] A second delete request for a pool already being deleted does not start the work again.
- [ ] The child columns the deletes and the foreign-key checks look up are indexed. Confirm with `EXPLAIN QUERY PLAN`, and check what building the index costs on a large table.
- [ ] A pool with a live workload is still refused, with nothing deleted.
- [ ] A test with a large history deletes a pool while another connection writes, and asserts that writer's longest wait.

Until this is fixed, pause a pool with a long history instead of deleting it.

Related: #346, #376, #395. Separate from #401.



## Comment on the issue: "Root cause, measured" (verbatim)

## Root cause, measured (2026-12-22, MST)

Query plans come from an empty database built from the migrations at 872975e. Timings come from generated data: 10.2 GB, WAL, `foreign_keys=ON`, SQLite's default 2 MB page cache, 1.8 million `fleet_events`, 800,000 `host_commands`, 200,000 placements on 12 hosts. The pool has 6 placements, all on one host. This was run on a fast local SSD, so compare **pages read**, not seconds, with production. Production's own database was not used.

The time goes into SQLite's foreign-key checks, not into finding the pool's rows. For each deleted `workload_placements` row SQLite looks for child rows, and three of those lookups are very wide:

| Child lookup, once per deleted placement | Plan at 872975e |
|---|---|
| `fleet_events(placement_id)` | `SCAN fleet_events` (every event) |
| `fleet_events(placement_id,host_id,target_id)` | `SEARCH … fleet_events_host_kind_time_idx (host_id=?)` (every event of the host, each fetched from the table) |
| `host_commands(placement_id,host_id,backend_id,host_epoch)` | `SEARCH … host_commands_host_kind_issued_idx (host_id=?)` (every command of the host, each fetched from the table) |

`adoption_operations(replacement_placement_id)` and `(profile_id)` are scans too, on a small table.

| Statement of `delete_pool` | Rows | Pages read, now | Pages read, indexed |
|---|---|---|---|
| `DELETE FROM fleet_events` | 6 | 225,609 | 54 |
| `DELETE FROM workload_placements` | 6 | **2,731,269** (7.9 s) | **63** (4 ms) |
| `DELETE FROM runner_pools` | 1 | 66,912 | 74 |
| the other ten together | | about 280 | about 280 |

- **An index on `fleet_events(placement_id)` alone is not enough:** `DELETE FROM workload_placements` still reads 431,086 pages, because of the `host_commands` lookup. With `host_commands(placement_id,host_id)` as well it reads 63. The existing `host_commands_placement_idx (placement_id,kind)` doesn't help: the planner prefers the host index for that key.
- **`DELETE FROM runner_pools`** scans `runner_events` and `gitlab_jobs` (no index on `pool_id`). It also removes the pool's runners and capacity samples by cascade in one statement, which grows with the pool's history even when indexed.

### Cost of building the indexes

`CREATE INDEX` holds the write lock while it reads the whole table.

| Index | Pages read | Time here | Index size |
|---|---|---|---|
| `fleet_events(placement_id)`, partial | 225,648 | 3.0 s | 27 MB |
| `host_commands(placement_id,host_id)` | 401,088 | 4.1 s | 66 MB |
| `runner_events(pool_id)`, partial | 33,498 | 0.5 s | 4 MB |
| `adoption_operations` (two), `gitlab_jobs(pool_id)` | 42 each (tables empty here) | under 0.01 s | |

Seconds here don't carry over to production. One full read of `fleet_events` took 165.5 s there under load and 0.6 s soon after, probably from cache. So the builds could take minutes on a cold cache, and the upgrade has to plan for that.

## Points for the plan and the tests

These are part of the acceptance criteria.

1. Index every child lookup above, and prove each plan with `EXPLAIN QUERY PLAN` in a test that covers **all** foreign keys pointing at the tables `delete_pool` deletes from, composite keys included. A lookup by `host_id` alone counts as a failure.
2. Delete in small committed batches, bounded by rows, including what `runner_pools` cascades to (runners, capacity samples, runner events). The pool row goes last. Re-check for a live workload inside each batch's transaction.
3. A repeated or concurrent delete, a client that goes away, and a restart must all be safe, and a pool left in `deleting` must be finishable. Nothing may start work for a pool in `deleting`.
4. Index build during an upgrade: state how long the lock is held and what the API, the reconciler (it runs the migrations too) and the health check do meanwhile. Keep the locked time as short as possible and document it for the operator.
5. Tests: one that fails on the old code for this reason, and one where another connection keeps writing during a large delete and its longest wait is asserted well under `busy_timeout`.
6. Sibling deletes with the same defect: check host deletion, repository and user deletion, and retention (`DELETE FROM fleet_agent_logs WHERE received_at < ?` in the reconciler is unbatched, and its only index leads with `host_id`). Fix what has the same shape and is small; list the rest here.



## Code to read

- `delete_pool` in `crates/gridops-core/src/fleet/targets.rs` (one `BEGIN IMMEDIATE` with all 13 deletes).
- Its caller `delete_runner_pool` in `crates/gridops-api/src/resources.rs`.
- The batching pattern to follow: `crates/gridops-core/src/retention.rs`.
- Migrations: `migrations/` (use the next free number, and check it again before the PR; another story may take one first).
- `crates/gridops-core/src/db.rs` runs the migrations at start, in both the API and the reconciler.
- Clients of the delete endpoint: `src/` (the web UI), `docs/fleet-api.md`, `docs/openapi`.

## Points the plan must settle

1. **Two indexes for `DELETE FROM workload_placements`, not one:** `fleet_events` by placement, and `host_commands` by placement and host. With only the first it still reads every command of the host. Compare adding a new `host_commands` index with replacing `host_commands_placement_idx (placement_id, kind)`, and say which and why (writes, size, other queries that use the old index). Also index the other child lookups the measurement names (`adoption_operations` by `replacement_placement_id` and by `profile_id`, `runner_events` and `gitlab_jobs` by `pool_id`, and any other foreign key into a table the deletion deletes from that lacks one).
2. **Batches:** each batch is its own short transaction, children before parents, bounded by rows, with a re-check inside the batch's transaction that the pool has no live workload. Nothing is deleted for a pool with a live workload. Include the rows `runner_pools` cascades to (runners, capacity samples, runner events): the pool row goes last, when its cascade has nothing left to do. A crash or a dropped request between batches must leave a state that the next request, or the reconciler, finishes.
3. **Who does the work** (the request, a background task in the API, or the reconciler), what the HTTP answer means to existing clients (`src/`, `docs/fleet-api.md`, `docs/openapi`), and how a second request for the same pool behaves (it must not start the work again, and two at once must both end cleanly with the work done once). Prefer the smallest change that meets the issue.
4. **Pools already in `deleting`:** a pool left in `deleting` by the old code, with its history intact, must be finishable, but must NOT start being deleted merely because the new version was deployed: the operator approves that deletion separately. If the design would resume such a pool on its own (for example a reconciler sweep of every pool in `deleting`), say so plainly in the plan and require a new delete request for it instead. Nothing may start new work (placements, runners) for a pool in `deleting`.
5. **The index build during the upgrade:** `CREATE INDEX` holds the write lock while it reads the whole table, which can take minutes on a cold production database of about 10 GB. Consider reading the tables into the page cache before the migration takes the lock, one migration per large index (so each holds the lock for one table only), and what the second process that also runs migrations does meanwhile (5 s `busy_timeout`, its restart policy, the health check). State what is guaranteed and what is only likely, and put that in `docs/` for the operator.
6. **Sibling deletes:** host deletion is a soft delete; check it, repository deletion, user deletion and retention for the same defect (an unbatched delete, or a foreign-key check without an index). Fix the small ones of the same shape in this change: the reconciler's unbatched `DELETE FROM fleet_agent_logs WHERE received_at < ?` (its only index leads with `host_id`) is one candidate. List the others in the handoff so they can be posted as a comment on #402.

## Tests (required; they must use the real path)

Real SQLite files in WAL mode, opened through `connect_database_path`, with foreign keys on. No in-memory database and no mocks of SQLite for these.

1. **A plan test over every foreign key** that points at a table the deletion deletes from, composite keys included: `EXPLAIN QUERY PLAN` of the child lookup shows no `SCAN` and no `SEARCH` by `host_id` alone. Derive the list of foreign keys from the schema (`pragma_foreign_key_list`) so a future foreign key without an index fails the test.
2. **A test that fails on the old code for the reason in the issue.** Prefer a measure that does not depend on the machine's speed (query plans, rows or steps read, batch sizes, lock-holding statements) over wall time.
3. **A large deletion while another connection keeps writing:** every write succeeds, and the writer's longest wait is asserted well under `busy_timeout`.
4. **Interrupted between batches, then requested again:** it finishes, and the progress already made is kept (rows deleted before the interruption stay deleted; the pool stays in `deleting` until the end).
5. **Two deletions of one pool at once:** both end cleanly, and the work is done once.
6. **A live workload that appears before or during the deletion:** the deletion is refused, and that workload's rows are intact.
7. **Other pools' rows on the same host are untouched.**

While working, run only the tests of the crates you change; run the full configured suite only where the pipeline requires it. No repeated full-suite runs to look for flakes. Keep `CARGO_BUILD_JOBS=2` and `RUST_TEST_THREADS=2` from the environment, and do not set `CARGO_TARGET_DIR`.

## Rules for the change

- **The repository is public:** no production data, real machine names, site addresses or secrets in code, tests, docs or handoffs. Say "production".
- Never contact a live GridOps server or its database. Tests build their own data.
- The pull request body says `Closes #402`, states how long the upgrade may hold the write lock (what is guaranteed and what is likely), and how to roll back (what the migration leaves behind and whether the old version runs against the migrated schema).
- Keep the change to what the issue needs; no unrelated refactors.
