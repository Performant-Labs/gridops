-- #342: the API acknowledges a GitHub delivery first and processes it in the
-- background; a sweep retries the deliveries left `received` or `failed`.
-- Each failed processing counts one attempt and sets the next one after a
-- backoff (the shape of `github_runner_cleanup`, 0009). A NULL
-- `next_attempt_at` means the delivery is due. A constant-default ADD COLUMN
-- changes only the schema: the table is not rewritten.
ALTER TABLE webhook_deliveries ADD COLUMN attempts INTEGER NOT NULL DEFAULT 0;
ALTER TABLE webhook_deliveries ADD COLUMN next_attempt_at INTEGER;

-- #343: retention prunes only processed deliveries, inside SQLite's single
-- write lock. The status index alone would read every processed row (most of
-- the table) and sort them, so each prune walks a partial index by age.
-- Building each index reads every row once, at deploy.

-- The 90-day row prune.
CREATE INDEX webhook_deliveries_processed_received_idx ON webhook_deliveries(received_at)
 WHERE status='processed';

-- The payload clear: a row leaves this index once its payload is cleared, so
-- no batch reads the rows earlier batches cleared.
CREATE INDEX webhook_deliveries_payload_prune_idx ON webhook_deliveries(received_at)
 WHERE status='processed' AND payload IS NOT NULL;
