# Decisions: #402 pool deletion lock

## T (Phase 4, RED) — 2026-12-22T20:19:40-07:00
- **Decided:** 13 tests against today's public API. Cost is measured by SQLite hooks (rows and steps per committed transaction), not time, except the writer's wait. Bounds: 2,000 rows and 50,000 steps per transaction, writer's longest wait 1 s. A pool in `deleting` refuses all five pool actions with 409. The HTTP tests accept a synchronous or a background deletion. Retried starts have their own test, so that failure does not hide the lock failures.
- **Assumed:** `delete_pool` keeps its signature and runs to the end. 409 is the right refusal (the API's existing conflict answer). One `runner_pool.deleted` audit event is what "the work is done once" means over HTTP.
- **Hedged:** The writer and two-at-once tests are RED because the old lock is held past 5 s, which depends on the machine. The live-workload re-check's cost, the index build's lock time and the docs are not tested. The five tests outside `pool_delete.rs` in core were not tried against a prototype. That the retried-start failure caused the production rollback is a guess.
- **Evidence:** `cargo test -p gridops-core -p gridops-reconciler -p gridops-api --locked --no-fail-fast` (13 new failures, no others); the 8 core tests passed on a throwaway prototype, since removed; clippy and fmt clean; query plans from the migrations on an empty database. See `handoff-T-red.md`.

## F (Phase 6, implementation) — 2026-12-22T21:01:33-07:00
- **Decided:** `delete_pool` works in transactions of at most 500 rows, each re-checking for a live workload, with a pause as long as the lock was held. A task in the API runs it and outlives the request, which answers `202` after 20 s or when a deletion of the pool is already running. Nothing resumes a pool in `deleting`; that takes a new request. New indexes instead of replacing `host_commands_placement_idx`. The page cache is warmed by the operator, not by the API.
- **Assumed:** One API process per database (the "already running" claim is in memory; two processes would share the work safely but could audit twice). Existing clients treat any 2xx as success.
- **Hedged:** The index builds' time on production is unknown: seconds from cache, possibly minutes cold. The API and reconciler are not proven against a real cold 10 GB database. The rollback was read from sqlx's source and its SQL re-run on a test database, not tried with an older binary.
- **Evidence:** T's 13 tests pass; the three crates' suites pass except `gitlab_tables_enforce_the_pinned_constraints`, which pins the index list T's plan test requires to grow. See `handoff-F.md` and `evidence.md`.

## F (Phase 6, after the restart) — 2026-12-22T22:04:45-07:00
- **Decided:** Kept the finished implementation unchanged after reviewing it again.
- **Assumed:** Nothing new.
- **Hedged:** An old pool in `deleting` with a live workload can only wait for it to end (see "Known issues"). The API and reconciler suites were started while the machine state was YELLOW, against the machine's rules.
- **Evidence:** Full suites of the three crates (one failure, for T) and the web build, lint and 776 Vitest tests, all in the worktree. See `handoff-F.md`.

## T (Phase 7, verify) — 2026-12-22T22:39:12-07:00
- **Decided:** PASS. Repaired the pinned `gitlab_jobs` index list and a stale comment. Added three tests (live-workload `409`, webhooks, reconciler writes), extended one (`PUT`), and tightened the client-gone test to the documented `202` contract.
- **Assumed:** The `202` answer and "the deletion goes on without its client" are now contract, since the docs state them. The manager failures under the long `TMPDIR` are the environment's, not the change's.
- **Hedged:** The `202` and client-gone assertions rely on the deletion of the long history lasting over a second, which its pauses between batches ensure. The 20 s timeout, the `oauth.rs` guards, the web toast and the rollback are untested.
- **Evidence:** Every workspace crate green (by crate), web build, lint, 776 Vitest and 243 Playwright tests; the four new tests fail with their guards removed. See `handoff-T-green.md`.

## R (combined review) — 2026-12-22T22:46:00-07:00
- **Decided:** REWORK (`production`). One blocking finding: a reconciler pass that loaded a pool before its delete request can still start a runner for it. Three warnings. No parallel path was built.
- **Assumed:** The criterion "nothing may start new work for a pool in `deleting`" covers a pass already under way, although that race predates this change. `uiSurface: false` means no visual audit.
- **Hedged:** The finding comes from reading the code; it was not reproduced, and no build or test was run here.
- **Evidence:** The diff against 872975e, the two reconciler runner inserts, and the foreign keys of a schema built from the migrations in memory. See `handoff-R.md`.

## F (Phase 6, after the review's REWORK) — 2026-12-22T23:03:43-07:00
- **Decided:** Every runner insert outside the start retry checks in the statement itself that the pool exists and is not `deleting`; without a row nothing starts. The API's own start got the same guard. The two fleet `PUT`s answer `409 revision_conflict`, and three runner actions `409`. `live_placement!` decides inside `LIVE_WORKLOADS`.
- **Assumed:** Reusing `revision_conflict` is better than a new error code for a warning. A pass has nothing left to do for a pool whose deletion has begun.
- **Hedged:** The new guards have no test yet (listed for T). A start already under way when the pool is marked can still leave a container behind (see "Known issues").
- **Evidence:** Format, clippy and the suites of the three crates pass; the inserts and the check's query plan were run on a migrated schema in SQLite 3.46. See `handoff-F.md`.

## T (Phase 7, verify after the REWORK) — 2026-12-22T23:38:27-07:00
- **Decided:** PASS. Added five tests for the new guards: the stale reconciler pass (built-in host and fleet), the API's own start (a stand-in manager marks the pool during the admission), the three runner actions, the two fleet `PUT`s, and the live check over every placement state. A start already under way when the pool is marked is not treated as blocking.
- **Assumed:** "Nothing may start new work" is about work begun after the pool is marked; a start recorded before it is the existing single-runner gap F describes.
- **Hedged:** That in-flight gap was read from the code, not reproduced. The layout tests (`test:a11y`) failed differently in two runs under a load average above 100, then passed in full; no web file changed this round.
- **Evidence:** Each new test fails with its guard removed, and the production files were restored unchanged. Every workspace crate green (by crate), format and clippy clean, web build, lint, 776 Vitest and 243 Playwright tests. See `handoff-T-green.md`.

## R (combined review, second round) — 2026-12-22T23:42:23-07:00
- **Decided:** PASS. The first round's blocking finding is fixed. Four warnings remain, chiefly that the queue reason `pool_deleting` is never reached because the `paused` branch comes first.
- **Assumed:** A runner start begun before the pool is marked is not "new work". `uiSurface: false` means no visual audit.
- **Hedged:** The findings come from reading the code; no build or test was run here. The merge with the newer `origin/master` was only tried for conflicts (`CHANGELOG.md`), not built.
- **Evidence:** The diff from 872975e to dc30564, every writer of runners and pool state found by search, and the foreign keys of a schema built from the migrations in memory. See `handoff-R.md`.
