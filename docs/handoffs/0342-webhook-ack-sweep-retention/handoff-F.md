# Handoff-F: Phase 6 - #342 + #343: acknowledge webhooks first, sweep leftovers, prune only processed payloads

**Date:** 2026-12-12
**Branch:** fix/342-webhook-ack-sweep-retention (base 13748fc, T-red)
**Issue:** #342 (and #343, epic #346)

## What was done
- `migrations/0060_webhook_delivery_retries.sql` (new): adds `webhook_deliveries.attempts INTEGER NOT NULL DEFAULT 0` and `next_attempt_at INTEGER`, plus two partial indexes on `received_at`: `webhook_deliveries_processed_received_idx` (`WHERE status='processed'`) and `webhook_deliveries_payload_prune_idx` (`WHERE status='processed' AND payload IS NOT NULL`).
- `crates/gridops-core/src/retention.rs`:
  - The `WebhookDeliveries` prune deletes only `processed` rows, through `INDEXED BY webhook_deliveries_processed_received_idx`.
  - New `WEBHOOK_PAYLOAD_CLEAR_BATCH`, a closed `const` UPDATE that sets `payload=NULL` through `INDEXED BY webhook_deliveries_payload_prune_idx`.
  - New `clear_webhook_payloads`, which runs that statement through the existing `delete_in_batches`.
  - New shared consts: `WEBHOOK_RETENTION_DAYS_KEY`, `DEFAULT_WEBHOOK_RETENTION_DAYS = 14` and `WEBHOOK_SWEEP_MARKER_KEY = "lastWebhookSweepAt"`.
- `crates/gridops-reconciler/src/main.rs`:
  - The webhook row cutoff is now the fixed `WEBHOOK_ROW_RETENTION_DAYS = 90`.
  - New `clear_webhook_payloads(app, now)`. It runs only once the sweep marker exists, reads `webhookRetentionDays` with a default of 14, logs a failure and doesn't fail the pass.
  - New `setting_exists` helper.
- `crates/gridops-api/src/webhooks.rs`:
  - `receive` is now ack-first. It records the delivery, offers the id to the queue and answers 202 `{accepted:true}`.
  - `process_stored` and `StoredDelivery`/`Processed` are extracted from `retry`. `retry` now calls `process_stored`.
  - `mark_delivery_processed` now clears `error` and `next_attempt_at`.
  - `mark_delivery_failed` now counts the attempt and sets the backoff in one UPDATE. It returns the attempt count.
  - Mounts `mod sweep` and re-exports `WebhookQueue` and `SWEEP_GRACE_MILLIS`.
- `crates/gridops-api/src/webhooks/sweep.rs` (new):
  - `WebhookQueue`, a bounded mpsc of delivery ids. A full queue leaves the delivery to the sweep.
  - The single background loop `run`, which `select!`s between offered ids and a 30 s sweep interval. The first pass runs at once.
  - `process_offered`.
  - `run_pass` (returns `SweepReport`), which takes due rows oldest first, 25 per batch and at most 4 batches, then upserts the marker and logs one line when it did work.
  - `sweep_one`.
- `crates/gridops-api/src/state.rs`: new `AppState.webhook_queue` field and `AppState::start_webhook_processor()` (returns `Option<JoinHandle<()>>`, like `start_speed_refresher`). `AppState::new` starts nothing.
- `crates/gridops-api/src/main.rs`: starts the processor next to the speed refresher.
- `crates/gridops-api/src/resources.rs`:
  - A new overview alert, "N webhook deliveries are waiting to be processed". It counts signed `received` rows older than the grace, with `failed_webhooks`' scoping.
  - The settings read and save use the shared key, and the default is 14.
- `src/routes/settings.general.tsx`: the label is now "Webhook payloads" (read-only and edit views), and the edit row has a description of the rule.
- `docs/webhooks.md` (new): the ack-first flow, the sweep and its retries, the approved retention rule, and how an operator shrinks the file with `VACUUM`.
- `README.md`: the webhook feature line links the new doc.
- `CHANGELOG.md`, Unreleased:
  - Upgrading: migration 0060 and the retention default change.
  - Fixed: #342 and #343.

## Design decisions
- **One processor by construction (A ruling 3).** The queue's receiver sits in an `Arc<Mutex<Option<_>>>` on `AppState`. `start_webhook_processor` takes it once, so a second call returns `None`. The offered ids and the sweep share one loop, so at most one delivery is ever processed, and the worker and the sweep can't race.
  - An offered id is re-read with `status='received' AND signature_valid=1` first. The sweep may already have taken it.
  - Alternative considered: a processor trait for tests. Not needed: T's tests work against the real state.
- **Backoff in SQL, constants in Rust.** `mark_delivery_failed` is the single writer of `failed`, and the inline GitLab path and manual `retry` call it concurrently with the processor.
  - It does `attempts=attempts+1, next_attempt_at=?+min(? << min(max(attempts,0),?),?) ... RETURNING attempts`, with `RETRY_BACKOFF_BASE_MS`/`_CAP_MS`/`_MAX_DOUBLINGS` bound.
  - The right-hand side reads the old `attempts`, so the update is atomic. The shape matches `github_cleanup_backoff_ms`: 30 s doubling, capped at 1 h.
  - Alternative considered: read then write, which could race and double-count.
- **`process_stored` returns `ApiResult<Processed>`.**
  - An outer `Err` means nothing was processed or marked. That covers an unsigned delivery, a missing or invalid payload, or a database error.
  - `Processed::Failed { error, attempts }` means the delivery was marked failed.
  - This keeps `retry`'s existing 400s unchanged: a processed row whose payload was cleared still answers "Webhook payload is unavailable." and isn't marked failed.
  - The sweep marks an outer-`Err` row failed itself, so a corrupt stored payload uses up its attempts instead of returning every pass.
- **Values T left open:** a grace of 60 s, 10 attempts (about 3 h of retries), batches of 25 with at most 4 per pass, a sweep every 30 s, and a queue capacity of 1,024.
- **Manual retry:** a failed manual `retry` counts an attempt, because it uses the same writer. It isn't refused after the automatic limit, so an administrator can still retry a delivery the sweep gave up on.
- **Sweep query:** `INDEXED BY webhook_deliveries_status_idx` with `status IN ('received','failed')`, so it reads only the few unprocessed rows and never walks the age index through processed rows. If the index is ever missing, SQLite refuses to prepare the statement, which fails loudly. I added no third index, because each partial index build reads the whole table at deploy.
- **Overview counts only signed `received` rows.** An unsigned one is never swept, so counting it would raise an alert nothing clears.

## Reuse / extend-vs-new
- Extended `retry`'s stored-delivery dispatch into `process_stored` (A ruling 1). `retry`, the background processor and the sweep all use it, and none calls `process` or `gitlab::reprocess` directly.
- Extended the existing `mark_delivery_processed`/`mark_delivery_failed`. They remain the only writers of those statuses, used by every path including `receive_gitlab`, which is unchanged.
- Retention: closed `const` statements and the existing `delete_in_batches` loop (ruling 5). There's no second batch loop. The shared consts follow the `snapshot_retention::RETENTION_DAYS_KEY`/`DEFAULT_RETENTION_DAYS` precedent.
- Background task: follows `start_speed_refresher` (started from `main`, returns `Option<JoinHandle>`).
- Marker: follows `lastGithubSyncAt` (a `settings` upsert).
- Overview: an alert next to `failed_webhooks`.
- New objects, each named in A's rulings: `webhooks/sweep.rs` (ruling 3: "a child of `webhooks`, next to `gitlab.rs`"), `WebhookQueue` (ruling 3: the sender handle on `AppState`) and `docs/webhooks.md` (finding 11: there was no webhook section).

## Architecture notes for A
- New child module `webhooks::sweep`. New `AppState` field `webhook_queue` (crate-private) and public method `start_webhook_processor`. `main` spawns one more long-running task.
- Schema: migration 0060 adds two columns and two partial indexes. There's no table rebuild.
- New public items in `gridops_core::retention`: `WEBHOOK_RETENTION_DAYS_KEY`, `DEFAULT_WEBHOOK_RETENTION_DAYS`, `WEBHOOK_SWEEP_MARKER_KEY`, `WEBHOOK_PAYLOAD_CLEAR_BATCH` and `clear_webhook_payloads`.
- The dependency direction is unchanged. The API and the reconciler coordinate only through the `settings` marker, with no IPC.
- Contract change: a GitHub webhook's 202 body no longer carries `"processing":"failed"`, because processing hasn't happened yet. Nothing in the repo reads it.

## Deviations from spec / wireframe
- None in behaviour.
- Brief req 1's "a bad signature is still rejected before anything is stored" is built as A finding 9 ruled: the row is recorded, marked `rejected` and answered 401, as today. It is never offered or swept.
- Req 5: no fleet health or metrics surface reports webhook state, so the count goes in the overview alerts (A ruling 8).

## Tier 1 self-check (incl. tests now GREEN)
Every run used the run's build env and process guard. `crates/gridops-core/src/db.rs` was touched first, so the migration embed was rebuilt.
```
cargo fmt --all -- --check                                             -> FMT=0
cargo +1.98.1 clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl
                                                                       -> Finished, exit 0
cargo test -p gridops-core --test retention                            -> test result: ok. 10 passed; 0 failed
cargo test -p gridops-reconciler --bin gridops-reconciler              -> test result: ok. 187 passed; 0 failed
cargo test -p gridops-api --bin gridops-api                            -> test result: ok. 205 passed; 0 failed; 4 ignored
  incl. webhooks::sweep_tests::* (8/8) and gitlab_tests::a_failed_delivery_is_swept_through_the_gitlab_arm ... ok
cargo test -p gridops-api --test control_plane_contracts               -> test result: ok. 42 passed; 0 failed
cargo test -p gridops-api --test fleet_http                            -> test result: ok. 177 passed; 0 failed
  incl. webhooks::a_delivery_left_received_when_the_api_stopped_is_processed_after_it_restarts ... ok
        webhooks::webhook_retention_is_fourteen_days_unless_a_value_is_stored ... ok
cargo test -p gridops-core (all suites)                                -> all ok except fleet_schema:
  test result: FAILED. 14 passed; 3 failed   (see "Tests that look wrong")
```
The frontend change (a label and one `description` prop on `SettingsRow`, which already takes it) wasn't linted or type-checked. There is no `node_modules` in the worktree or the primary checkout.

## Evidence appendix
docs/handoffs/0342-webhook-ack-sweep-retention/evidence.md. It covers:
- `payload` is nullable;
- the status index exists;
- `receive_gitlab` uses the shared marks;
- `reprocess` refuses `unmatched`;
- `setting_i64`/`stored_i64` fall back;
- `cleanup_retention` runs on every pass;
- `ApiError` is `Debug` and converts from `sqlx::Error`.

## Tests that look wrong (for T)
`crates/gridops-core/tests/fleet_schema.rs` has three existing upgrade guards that list every column a migration appends to an existing table. They fail on 0060's two required columns, which T's own tests name:
- `additive_upgrade_preserves_every_legacy_row_index_and_trigger`
- `gitlab_upgrade_from_0046_keeps_the_fleet_graph_and_every_reference`
- `the_0048_rebuild_keeps_every_target_and_reference`

They fail with `webhook_deliveries: added columns left: [("attempts", "INTEGER"), ("next_attempt_at", "INTEGER")] right: []`, and then `changed legacy schema: webhook_deliveries`.

The fix is test-only, the same one each earlier column-adding migration made (0055 to 0057). I verified it in a scratch worktree, outside this one and since removed: with it, `fleet_schema` passes 17/17.
1. `ADDED_BY_0050`: change the size from 5 to 6, and add `("webhook_deliveries", &["attempts INTEGER NOT NULL DEFAULT 0", "next_attempt_at INTEGER"])`.
2. `LEGACY_ADDED_COLUMNS` and `FLEET_ADDED_COLUMNS`: add `("webhook_deliveries", &[("attempts", "INTEGER", Some(0)), ("next_attempt_at", "INTEGER", None)])`.
3. The inline added-columns list in `the_0048_rebuild_keeps_every_target_and_reference` (after the `fleet_hosts` entry, about line 1540): add the same `webhook_deliveries` entry.

Then run `cargo fmt`. I did not edit the file. This is the only failing test. T's RED handoff ran core `retention` and `--lib` but not `fleet_schema`.

## Known issues
- `fleet_schema` stays 14/17 until T applies the update above.
- Build time of the migration's two partial indexes on a production-size database isn't measured (A's deploy note). The CHANGELOG Upgrading entry says the build reads the whole table once per index.
- A finding 10 (`rejected`/`dismissed` rows are never pruned) is still open for O and the operator. The brief's literal rule is built.
- `tests/a11y/api-fixtures.json` still records `"webhookRetentionDays": 90`. It's a recorded fixture, not a default, so it's left for U/S, as T noted.
- The UI label changes from "Webhook deliveries" to "Webhook payloads", so any visual baseline of the settings page changes (U/S).

## Files changed
- migrations/0060_webhook_delivery_retries.sql (new)
- crates/gridops-core/src/retention.rs
- crates/gridops-reconciler/src/main.rs
- crates/gridops-api/src/webhooks.rs
- crates/gridops-api/src/webhooks/sweep.rs (new)
- crates/gridops-api/src/state.rs
- crates/gridops-api/src/main.rs
- crates/gridops-api/src/resources.rs
- src/routes/settings.general.tsx
- docs/webhooks.md (new)
- README.md
- CHANGELOG.md
