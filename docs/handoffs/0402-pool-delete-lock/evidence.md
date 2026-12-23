# Evidence: #402 pool deletion lock

Facts in unchanged code that the change relies on.

- **Fact:** An API request ends after 30 seconds, so a deletion inside the request is dropped then; the handler answers `202` after 20.
  **Source:** `crates/gridops-api/src/main.rs:146-149`
  **Verbatim excerpt:**
  > .layer(TimeoutLayer::with_status_code(
  >     StatusCode::REQUEST_TIMEOUT,
  >     Duration::from_secs(30),
  > ))
- **Fact:** A reconciler pass that begins after a pool was marked `deleting` does not load it, so it neither starts work for it nor resumes its deletion. A pass that loaded it earlier is stopped by the two runner inserts, which are in the diff.
  **Source:** `crates/gridops-reconciler/src/main.rs:925`
  **Verbatim excerpt:**
  > WHERE p.state != 'deleting'"#
- **Fact:** A failed start is not retried for a pool in `deleting`.
  **Source:** `crates/gridops-core/src/fleet/retry.rs:205`
  **Verbatim excerpt:**
  > "paused" | "draining" | "deleting"
- **Fact:** The API's own runner starts refuse a paused pool, and a pool marked `deleting` is always paused. A pool marked after this read is stopped by the runner insert, which is in the diff.
  **Source:** `crates/gridops-api/src/resources.rs:4348-4350`
  **Verbatim excerpt:**
  > if pool.paused {
  >     return Err(ApiError::Conflict("Runner pool is paused.".into()));
  > }
- **Fact:** An intent has at most one placement, so 50 intents bound the placements of one round of a batch.
  **Source:** `migrations/0022_fleet_foundation.sql:238`
  **Verbatim excerpt:**
  > intent_id TEXT NOT NULL UNIQUE,
- **Fact:** A placement is retried by at most one intent, and the lookup by the retried placement is indexed.
  **Source:** `migrations/0041_placement_start_retry.sql:12-13`
  **Verbatim excerpt:**
  > CREATE UNIQUE INDEX workload_intents_retry_of_idx ON workload_intents(retry_of_placement_id)
  >   WHERE retry_of_placement_id IS NOT NULL;
- **Fact:** The live-workload check reads placements by state through an existing index, and held allocations through an existing partial one.
  **Source:** `migrations/0028_fleet_bootstrap.sql:18`
  **Verbatim excerpt:**
  > CREATE INDEX workload_placements_state_idx ON workload_placements(state,updated_at);
- **Fact:** A deleted placement cascades to at most one row, its finish-queue entry.
  **Source:** `migrations/0052_placement_finish_queue.sql:19`
  **Verbatim excerpt:**
  > placement_id TEXT PRIMARY KEY NOT NULL REFERENCES workload_placements(id) ON DELETE CASCADE
- **Fact:** Every connection gives up on the write lock after 5 seconds.
  **Source:** `crates/gridops-core/src/db.rs:47`
  **Verbatim excerpt:**
  > .busy_timeout(Duration::from_secs(5))
- **Fact:** The API migrates the database before it listens, so nothing answers during the index builds.
  **Source:** `crates/gridops-api/src/main.rs:87`
  **Verbatim excerpt:**
  > let database = connect_database(&config).await?;
- **Fact:** The API starts the webhook processor at startup, and its first sweep takes the signed deliveries a stopped API left unprocessed. The webhook test in `fleet_http/pool_delete.rs` relies on this.
  **Source:** `crates/gridops-api/src/main.rs:99-101`
  **Verbatim excerpt:**
  > // #342: webhooks are processed off the request path, and the sweep
  > // retries what is left; its first pass handles what a stopped API left.
  > let _webhook_processor = state.start_webhook_processor();
- **Fact:** The sweep processes signed `received` deliveries older than its grace, oldest first.
  **Source:** `crates/gridops-api/src/webhooks/sweep.rs:61-64`
  **Verbatim excerpt:**
  > WHERE status IN ('received','failed') AND signature_valid=1 AND payload IS NOT NULL
  >   AND ((status='received' AND received_at<?)
  >     OR (status='failed' AND attempts<? AND (next_attempt_at IS NULL OR next_attempt_at<=?)))
  > ORDER BY received_at LIMIT ?";
- **Fact:** Inserting a pool maps it to its installation, which is how an installation's webhook finds the seeded pool.
  **Source:** `migrations/0014_runner_pool_installations.sql:19-23`
  **Verbatim excerpt:**
  > CREATE TRIGGER `runner_pool_installation_after_pool_insert`
  > AFTER INSERT ON `runner_pools`
  > BEGIN
  > 	INSERT OR IGNORE INTO `runner_pool_installations` (`pool_id`,`installation_id`)
  > 	VALUES (NEW.`id`,NEW.`installation_id`);
- **Fact:** Returning from a Tart start before `claim.start` gives the lane back without waking the pass, so a start refused for a pool in `deleting` does not hold up other pools' Tart starts.
  **Source:** `crates/gridops-reconciler/src/tart_lane.rs:202-216`
  **Verbatim excerpt:**
  > impl Drop for TartClaim {
  >     fn drop(&mut self) {
  >         {
  >             let mut state = self.lane.state();
  >             state.claimed = false;
  >             state.in_flight = None;
  >         }
  >         // An admission that was refused or failed started nothing, and the
  >         // pass that asked carries on; a start that ran wakes the pass to
  >         // record how it ended and to ask for the pools held back meanwhile.
  >         if self.started {
  >             self.lane.wake.notify_one();
  >         }
  >     }
  > }
- **Fact:** The placement states the schema allows; the live-workload test walks this list.
  **Source:** `migrations/0022_fleet_foundation.sql:251`
  **Verbatim excerpt:**
  > state TEXT NOT NULL CHECK (state IN ('reserved','preparing','registering','starting','running','draining','stopping','stopped','cleaned','retryable','failed','uncertain')),
- **Fact:** Capacity can only be released once the placement's absence is proven, so tests record the proof first.
  **Source:** `migrations/0022_fleet_foundation.sql:444-450`
  **Verbatim excerpt:**
  > CREATE TRIGGER capacity_allocations_release_requires_proof
  > BEFORE UPDATE OF state ON capacity_allocations
  > WHEN NEW.state = 'released' AND NOT EXISTS (
  >   SELECT 1 FROM workload_placements p WHERE p.id = NEW.placement_id
  >   AND p.local_absence_proven_at IS NOT NULL AND p.delayed_starts_excluded_at IS NOT NULL
  > )
  > BEGIN SELECT RAISE(ABORT,'local absence and delayed start exclusion are required'); END;
- **Fact:** A machines-only pool with no queued work starts a fleet runner only below its minimum, so the stale-pass test's fleet pool has a minimum of 1.
  **Source:** `crates/gridops-reconciler/src/main.rs:2568-2578`
  **Verbatim excerpt:**
  > if !behind && placement == Placement::Machines {
  >     let active: i64 = sqlx::query_scalar(
  >         "SELECT COUNT(*) FROM runners WHERE pool_id=? AND deleted_at IS NULL
  >            AND status IN ('starting','online','idle','busy','paused','stopped')",
  >     )
  >     .bind(&pool.id)
  >     .fetch_one(&app.database)
  >     .await?;
  >     if active >= pool.min_count {
  >         return Ok(ProvisionAttempt::NoDemand);
  >     }
- **Fact:** The `reconcile` pool action starts runners itself, through the API's own start, for a pool below its desired count whose starts are not the reconciler's. The test of that start's guard goes this way.
  **Source:** `crates/gridops-api/src/resources.rs:4816-4818`
  **Verbatim excerpt:**
  > } else if host_on {
  >     for _ in active.len()..pool.desired_count as usize {
  >         provision(state, user, pool_id, None).await?;
- **Fact:** The built-in runner host is off unless its setting says otherwise, so tests of runner starts turn it on.
  **Source:** `crates/gridops-core/src/builtin_host.rs:55`
  **Verbatim excerpt:**
  > .unwrap_or(false)

## After the review: master merged in, review warnings fixed (2026-12-23, MST)

- **Merge:** `origin/master` at `b155bdb` (#403, #407) merged into the branch as `f3c7ab0`, a merge, no rebase. Only
  `CHANGELOG.md` conflicted (two hunks); both sides' entries are kept. Master adds no migration, so `0063` to `0067`
  are still the next numbers.
- **#407 overlap:** read the merged `crates/gridops-api/src/fleet/profiles.rs` and `crates/gridops-core/src/fleet/targets.rs`.
  `save_pool_fleet` checks `state='deleting'` inside its `BEGIN IMMEDIATE` before #407's `inMemoryTmp` check, so a
  profile save for a pool in `deleting` is refused with `revision_conflict` whatever `inMemoryTmp` says. The test
  `a_pool_being_deleted_refuses_new_fleet_settings` now also saves with `inMemoryTmp: true`, with and without room for it.
- **Review warnings fixed:** 1 (admission reports `pool_deleting` before `pool_paused`; the test writes `paused=1` and
  `state='deleting'` and asserts the reason), 3 (the `409` for a pool already `deleting` says to repeat the delete once
  the workload has ended; `docs/fleet-api.md` row narrowed; new API test), 4 (`pool_has_live_workloads` removed; its
  tests go through `mark_pool_deleting`). Warning 2 is #412.
- **Checks on the merged tree**, `CARGO_BUILD_JOBS=2`, `RUST_TEST_THREADS=2`, machine GREEN throughout:

| Check | Result |
|---|---|
| `cargo fmt --all -- --check` | pass |
| `cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` | pass |
| `cargo test --locked -p gridops-core` | 652 passed, 0 failed, 3 ignored (none new) |
| `cargo test --locked -p gridops-reconciler` | 198 passed, 0 failed |
| `cargo test --locked -p gridops-api --test fleet_http` | 199 passed, 0 failed, 1 ignored (not new) |
| `cargo test --locked -p gridops-api --test control_plane_contracts` | 42 passed, 0 failed |
| `npm run validate:openapi` | valid (72 warnings, as on master) |
