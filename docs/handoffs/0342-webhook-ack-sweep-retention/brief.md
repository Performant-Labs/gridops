# Brief: #342 + #343: acknowledge webhooks first, process in the background, sweep leftovers; prune processed payloads after 14 days

Title (Conventional Commit): fix(api): acknowledge webhooks first, sweep unprocessed deliveries, and prune only processed payloads

Issues: #342 and #343 (epic #346), one pipeline and one deploy. Rigor: in-session (operator). The PR closes both.

## The defects

1. **#342.** `crates/gridops-api/src/webhooks.rs` processes a GitHub delivery inside the HTTP request. When processing is slow or fails (3 deliveries failed at 8:23–8:25 AM MST on Dec 11, and about 105 sat in `received`), GitHub does not redeliver. Only the reconciler's 60 s GitHub poll covered the missing jobs. Rows left in `received` or `failed` are never retried.
2. **#343.** `crates/gridops-core/src/retention.rs` (`RetentionTable::WebhookDeliveries`) deletes whole `webhook_deliveries` rows older than `webhookRetentionDays` (default 90, in `crates/gridops-api/src/resources.rs`), whatever their status. So it can delete a delivery that was never processed. Payloads take about 2.4 GB of the 8.2 GB production database.

## Required behaviour

### #342: ack first, process in the background, sweep
1. **Ack first.** The webhook handler verifies the signature (unchanged), records the delivery as `received` with its payload in one short write, and answers **202** at once. It does not wait for processing.
   - A duplicate delivery id is still answered 2xx and recorded once, as today.
   - A bad signature is still rejected before anything is stored.
2. **Background processing.** Processing runs off the request path: a bounded in-process worker or queue fed by the handler, with the same processing code as today. It marks the row `processed` or `failed` (with `error`) exactly as today. Concurrency is bounded and doesn't add write-lock pressure: one processor at a time is fine. It must not reintroduce `busy_timeout` 503s (see #340/#356).
3. **The sweep.** A periodic sweep (in the API process or the reconciler; choose and record it in `decisions.md`) re-processes rows left in `received` (older than a short grace, so it never races the background worker) or `failed`.
   - Bounded retries: an attempt count and next-attempt time per row, with a migration if needed, and backoff.
   - After the last attempt the row stays `failed`, with its error and attempt count kept. It is never deleted by retention (see #343).
   - It works oldest first, in small batches.
   - On deploy, the existing unprocessed rows (about 93 in production) are re-processed by the sweep.
4. **Restart safety.** A delivery recorded but not yet processed when the process stops is picked up by the sweep after restart. Nothing is lost.
5. **Visibility.** Log a line per sweep pass that did work (re-processed / failed / given up), and expose the count of rows in `received` older than the grace wherever fleet health or metrics already report webhook state. If there is no such place, a log line is enough; say which in `decisions.md`.

### #343: retention, the approved rule (operator, 2026-12-11: "Approve 14 days")
6. **What is pruned.** The payload of a delivery whose status is `processed` and whose `received_at` is older than `webhookRetentionDays`. The payload column is cleared (NULL, or empty if the column is NOT NULL; use a migration if needed). The row (id, event, status, times, error) is kept.
7. **Never pruned:** a row in `received` or `failed`, whatever its age. This also applies to the whole-row deletion.
8. **Whole-row deletion** of `webhook_deliveries` continues only for `processed` rows older than 90 days (a fixed horizon, the old default). It never applies to `received` or `failed` rows.
9. **Default.** `webhookRetentionDays` defaults to 14 in settings (`resources.rs`, and anywhere else the default lives: UI and docs). A stored value is respected as today.
10. **Batches.** Use the existing `retention::prune` batching (batch size, `BATCH_PAUSE`, `MAX_BATCHES`) or the same pattern. Each payload-clearing batch is a small UPDATE over rows found through an index; add a partial or composite index if needed, so a batch never scans the table.
11. **Order.** No payload prune runs until the sweep has had its first pass on the deployed version, so the existing unprocessed rows are processed first. Retention never touches unprocessed rows anyway (req 7), so this is about order of work, not safety; record how it's ensured.
12. **Disk space.** Clearing payloads frees pages that SQLite reuses. Do not add a `VACUUM`, which holds the lock. Note in `docs/` what an operator does to shrink the file if they want to.

### Both
13. `docs/` (the webhook and retention sections; find them) describe the ack-first flow, the sweep and its retries, and the approved retention rule.
14. Everything else unchanged: signature checking, event handling semantics, other retention tables.

## Tests (T writes them first; RED before F)
- The handler answers 202 and records `received` without running processing: a test processor that blocks or fails doesn't delay or fail the response.
- A delivery whose processing fails is picked up by the sweep and ends `processed` when processing succeeds on retry. After the retry limit it stays `failed`, with its attempts recorded.
- A row recorded but not processed before a simulated restart is processed by the sweep.
- The sweep skips `received` rows younger than the grace.
- **Retention:** with rows of each status, some older and some newer than 14 days:
  - only `processed` rows older than 14 days have their payload cleared;
  - `received` and `failed` rows of any age keep payload and row;
  - only `processed` rows older than 90 days are deleted.
  - RED on today's code, which deletes by age regardless of status.
- `webhookRetentionDays` defaults to 14 when unset.
- Pruning runs in batches through an index: a query-plan test (`EXPLAIN QUERY PLAN`) shows no full scan, in the style of the existing admission index tests.
- Existing tests otherwise unchanged and green.

## Done when (after deploy, verified by the orchestrator)
- No delivery stays in `received` for more than a few minutes.
- The ~93 old unprocessed rows end `processed` or `failed` with attempts recorded.
- No `received` or `failed` row lost its payload.
- Processed payloads older than 14 days are pruned with no `busy_timeout` 503s.
- Payload bytes stop growing.

## Public repo
gridops is public. Don't name hosts, tailnets, runners or links in code, commits or docs. Say "production".
