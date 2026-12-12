# Decision journal: #342 + #343 Acknowledge webhooks first, sweep unprocessed deliveries, prune only processed payloads

## Phase 3 Architecture (A, up-front plan review) - 2026-12-12T03:29:47+00:00
- **Decided:** PASS. No block findings; 11 warn findings, 8 of them rulings (docs/handoffs/0342-webhook-ack-sweep-retention/handoff-A.md).
  - (1) The background worker, the sweep and `retry` all re-process a stored delivery through one function extracted from `retry` (`webhooks.rs:177-245`). It dispatches GitLab rows to `gitlab::reprocess` by `recorded_connection`. `receive_gitlab` keeps processing inside the request. Its leftover rows are swept through the shared function.
  - (2) The sweep runs in the API process. The reconciler does not depend on `gridops-api`, and processing takes `&AppState`.
  - (3) One task owns automatic processing. It reads a bounded mpsc channel of delivery ids (`receive` uses `try_send`) and runs the sweep on an interval in the same loop. The task re-checks the row's status before processing. Its handle lives on `AppState`, it is started from `main` like `start_speed_refresher`, and tests swap it through a `with_*` builder. The code goes in a child module of `webhooks`.
  - (4) Retry columns `attempts` and `next_attempt_at`, as in `github_runner_cleanup`, added with `ALTER TABLE ADD COLUMN` in migration 0060. Backoff has the same shape as `github_cleanup_backoff_ms`. There is one `mark_delivery_failed` and one `mark_delivery_processed` writer (the latter clears `error`), used by every path.
  - (5) Retention: `RetentionTable::WebhookDeliveries` gains `status='processed'` and a fixed 90-day cutoff. The payload clear is a closed `const` UPDATE run through `delete_in_batches`; the payload is set to NULL, with no column migration. Shared `WEBHOOK_RETENTION_DAYS_KEY` and `DEFAULT_WEBHOOK_RETENTION_DAYS = 14` consts in `gridops_core::retention` are used by both `resources.rs:3619` and reconciler `main.rs:3410`.
  - (6) A partial index for the clear (`status='processed' AND payload IS NOT NULL`), and a partial or composite index for the delete. Both index names are pinned in `tests/retention.rs`.
  - (7) Ordering across processes: the sweep upserts a `settings` marker (e.g. `lastWebhookSweepAt`), as `lastGithubSyncAt` is kept. The reconciler's payload clear runs only once the marker is set.
  - (8) Visibility: the stale-`received` count goes next to `failed_webhooks` in the overview alerts (`resources.rs:494-556`). Fleet health has no webhook state.
  - (9) A bad signature is still recorded and then marked `rejected`, as today, and the existing test checks it. The sweep selects only `signature_valid=1`.
  - (10) For O: read literally, `rejected` and `dismissed` rows are never deleted. Build the brief as written and confirm with the operator.
  - (11) Doc, UI and comment updates: the settings label, `retention.rs` docs, the test doc comment, and a new webhook section modelled on `docs/fleet-api.md` "Inventory snapshot retention".
- **Assumed:**
  - With no `survey.md`, the objects the brief names plus the ones the rulings name serve as the Reuse map, including at Phase 7.
  - One API process serves the database, so one in-process sweep is one processor. Two API replicas would need a row claim; not checked against the deploy files.
  - In SQLite, `ALTER TABLE ADD COLUMN` with a constant default only changes the schema, so it does not rewrite the 2.4 GB table.
  - Building the new partial index reads every row, including overflow pages, because `received_at` comes after `payload` in the column order. Its duration in production is not measured.
- **Hedged:**
  - Ruling 6 offers the delete a partial or a composite index; either is acceptable once its name is pinned in the plan test.
  - Ruling 7 makes gating the 90-day delete on the marker optional, since req 7 already protects unprocessed rows.
  - Whether a manual `retry` counts as an attempt or resets the count is left to F, recorded in `decisions.md`.
  - Ruling 3 leaves room for a processor trait if T's "blocking or failing processor" test cannot be written against the queue handle.
- **Evidence:**
  - Read in full: the brief, `crates/gridops-core/src/retention.rs`, `crates/gridops-core/src/fleet/registry/snapshot_retention.rs`.
  - Read in part:
    - `crates/gridops-api/src/webhooks.rs` (`receive`, `retry`, `dismiss_failed`, `process`, the marks, `verify_signature`, the test module);
    - `webhooks/gitlab.rs` (`receive_gitlab`, `recorded_connection`, `reprocess`);
    - `crates/gridops-api/src/main.rs` (startup and routes), `state.rs` (`AppState`), `fleet/health.rs` (`start_speed_refresher`);
    - `resources.rs` (overview alerts, `webhook_deliveries`, `webhook_delivery`, settings), `auth.rs:164`;
    - reconciler `main.rs` (`cleanup_retention`, `prune_retained_table`, `retry_github_runner_cleanup`, `github_cleanup_backoff_ms`, `lastGithubSyncAt`), `gitlab_lifecycle.rs:805-825`;
    - `crates/gridops-core/tests/retention.rs`, reconciler `snapshot_retention_tests.rs:370-430`;
    - `crates/gridops-api/tests/control_plane_contracts.rs:470-540, 880-930`;
    - migrations `0001` (`webhook_deliveries`), `0009`, `0034`, `0041`, `0043`, `0052`;
    - `docs/fleet-api.md:660-690`, `src/routes/settings.general.tsx`;
    - issue #343 body and comment (`gh issue view 343`).
  - Checked: both crates' `Cargo.toml` for the dependency direction, and every reader of `webhook_deliveries` and `webhookRetentionDays`.
  - Format precedent: `docs/handoffs/0335-prefetch-image-at-prepare/handoff-A.md` and its `decisions.md`.

## Phase 4 Tests RED (T) - 2026-12-12T04:20:01+00:00
- **Decided:** RED is valid (docs/handoffs/0342-webhook-ack-sweep-retention/handoff-T-red.md). Eight test files are staged; there is no production change.
  - Two binaries are compile-RED on four names: `retention::clear_webhook_payloads`, `retention::WEBHOOK_PAYLOAD_CLEAR_BATCH`, `webhooks::sweep::run_pass` and `AppState::start_webhook_processor`.
  - Six tests are runtime-RED on today's code: four in the reconciler, the 14-day settings default and the restart pickup.
  - Index names: two partial indexes on `received_at`, `webhook_deliveries_processed_received_idx` (`WHERE status='processed'`) and `webhook_deliveries_payload_prune_idx` (`WHERE status='processed' AND payload IS NOT NULL`). I chose these over A's composite option, so the existing `(<column><?)` plan pin applies unchanged.
  - The marker key is `lastWebhookSweepAt`; any stored value counts.
  - The sweep's first pass runs when the processor starts, which the restart test needs within 15 s.
  - Each failed processing counts as one attempt, including the inline GitLab failure.
  - Every new restart and wait helper lives in the test fixtures. `fleet_http`'s `restart` is split into `stop` and `start_again`, and its behaviour is unchanged.
- **Assumed:**
  - The grace is under one hour.
  - The retry limit is 2 to 30 attempts.
  - A pass takes at least 3 due rows.
  - The overview alert's title starts with "1 webhook delivery " and contains "waiting".
  - `AppState::new` starts no processing.
- **Hedged:**
  - `rejected`/`dismissed` pruning (A finding 10) and whether a manual `retry` counts as an attempt are left unpinned.
  - One-processor-at-a-time, the per-pass log line, the docs and the UI label are Phase 6 review items, not tests.
  - The background-processor test is compile-RED only: at runtime today it passes, because processing is still inline.
- **Evidence:**
  - Compile and runtime RED on 40e2629 plus the staged tests.
  - Stub A (names only, today's behaviour): every compile-RED test fails on an assertion except the processor guard.
  - Stub B (working sketch): all affected suites pass, and clippy 1.98.1 `--all-targets -D warnings` is clean.
  - 11 mutations (M3-M13) were each caught.
  - Stub B confirmed A's ruling-6 hazard. Even with both partial indexes, the plain statements plan through `webhook_deliveries_status_idx` plus a temp B-tree; `INDEXED BY` fixes it.
  - Both stubs and the scratch script were removed, and the production files have no diff from HEAD.

## Phase 6 Implementation (F) - 2026-12-12T04:46:01+00:00
- **Decided:** Implemented against T's RED (docs/handoffs/0342-webhook-ack-sweep-retention/handoff-F.md). Every authored test is GREEN; three existing `fleet_schema` upgrade tests need a test-only update for T (the new columns), verified in a scratch worktree.
  - Sweep location (A ruling 2): in the API process, in `webhooks/sweep.rs`. Processing takes `&AppState` (GitHub/GitLab clients, vault), and `gridops-reconciler` does not depend on `gridops-api`.
  - One task (ruling 3): `WebhookQueue` (bounded mpsc of delivery ids, capacity 1,024) lives on `AppState`; `AppState::start_webhook_processor` hands its receiver to one spawned loop that `select!`s between offered ids and a 30 s sweep interval (first tick at once). `receive` uses `try_send`; a full queue leaves the row `received` for the sweep. An offered id is re-read with `status='received'` before processing.
  - Shared processing (ruling 1): `process_stored` (extracted from `retry`) dispatches GitLab ids through `recorded_connection`/`reprocess` and GitHub ones through `process`, then marks the row. `retry`, the background processor and the sweep all use it.
  - One writer per status (ruling 4): `mark_delivery_processed` clears `error` and `next_attempt_at`; `mark_delivery_failed` increments `attempts` and sets `next_attempt_at = now + min(30 s << (attempts-1, at most 7), 1 h)` in one UPDATE ... RETURNING attempts.
  - Retry limit 10 attempts (about three hours of retries); grace 60 s; batches of 25, at most 4 per pass.
  - A manual `retry` that fails counts as an attempt (it goes through the same `mark_delivery_failed`). It is not refused after the automatic limit: an administrator can still retry a delivery the sweep gave up on.
  - Order mechanism (ruling 7): every pass upserts `lastWebhookSweepAt` (`retention::WEBHOOK_SWEEP_MARKER_KEY`); the reconciler's payload clear returns early until that row exists. The 90-day row delete is not gated.
  - Visibility (ruling 8): the overview raises "N webhook deliveries are waiting to be processed" (signed `received` rows older than the grace, with `failed_webhooks`' installation scoping), plus one log line per sweep pass that did work. No new endpoint or metric.
  - Retention (ruling 5): `WebhookDeliveries.prune_batch()` deletes only `status='processed'` rows, `INDEXED BY webhook_deliveries_processed_received_idx`; the reconciler uses a fixed `WEBHOOK_ROW_RETENTION_DAYS = 90`. The payload clear is `retention::WEBHOOK_PAYLOAD_CLEAR_BATCH` (`INDEXED BY webhook_deliveries_payload_prune_idx`) run through `delete_in_batches`. `WEBHOOK_RETENTION_DAYS_KEY` and `DEFAULT_WEBHOOK_RETENTION_DAYS = 14` are used by both `resources.rs` and the reconciler.
  - Docs location (finding 11): new `docs/webhooks.md` (ack-first, the sweep and retries, the approved retention rule, how an operator shrinks the file), linked from the README; CHANGELOG Upgrading and Fixed entries; settings label "Webhook payloads" with a description.
- **Assumed:**
  - One API process serves the database (as A assumed), so one in-process task is one processor.
  - The overview counts only signed `received` rows: an unsigned one (a crash between insert and `reject_delivery`) is never swept, so counting it would raise an alert nothing clears.
  - The sweep's due query uses `INDEXED BY webhook_deliveries_status_idx`, so it reads only `received`/`failed` rows; I added no index for it, to keep the migration to two full-table index builds.
- **Hedged:**
  - The frontend change (a label and a description prop) was not linted or type-checked: there is no `node_modules` in the worktree or the primary checkout.
  - Finding 10 (`rejected`/`dismissed` never pruned) is built as the brief says and is still open for O and the operator.
  - The migration's index build time on a production-size database was not measured (no copy available here).
- **Evidence:**
  - Tier 1: `cargo fmt --check` clean; `cargo +1.98.1 clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` clean; core `retention` 10/10; reconciler bin 187/187; `gridops-api` bin 205 passed (4 ignored as before); `control_plane_contracts` 42/42; `fleet_http` 177/177; `gridops-core` all suites pass except `fleet_schema` 14/17 (the three upgrade tests, test-only fix for T).
  - Unchanged-source facts: docs/handoffs/0342-webhook-ack-sweep-retention/evidence.md.

## T (Phase 7, GREEN + Tier 2)
- **Decided:** repaired the three `fleet_schema` upgrade guards as F described (test-only: `ADDED_BY_0050` 5 -> 6 with the `webhook_deliveries` clauses, plus the `webhook_deliveries` entry in `LEGACY_ADDED_COLUMNS`, `FLEET_ADDED_COLUMNS` and the inline 0048-rebuild list). `fleet_schema` is 17/17.
- **Assumed:** the `fleet_http` failures seen in full-suite runs (host_delete; uncertain; busy_database, release_preflight "database is locked") are load flakes. The host's load average was about 50 on 16 cores from other runs, a different test failed each run, and every one passes when re-run in isolation.
- **Hedged:** did not run the base commit's `fleet_http` under the same load to prove the flakes pre-exist.
- **Evidence:** handoff-T-green.md.

## A (Phase 7, anti-duplication gate)
- **Decided:** PASS. F extended `retry`'s dispatch into one `process_stored` (used by `retry`, the processor and the sweep), kept one `mark_delivery_processed` and one `mark_delivery_failed`, reused `delete_in_batches` for the payload clear, and shared the retention consts in `gridops_core::retention`. No parallel path.
- **Hedged:** the SQL backoff and the reconciler's Rust `github_cleanup_backoff_ms` are two copies of one shape, which A's Phase 3 ruling asked for. Sharing one helper is an optional follow-up.
- **Evidence:** handoff-A-dup.md.
