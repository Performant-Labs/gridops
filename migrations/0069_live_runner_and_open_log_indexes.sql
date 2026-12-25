-- Deleted runners and finished log streams are kept as history, and nearly
-- every row of both tables is one (a production fleet: 36 live runners of
-- 89,721). Two partial indexes hold only the rows the hot reads want.

-- A pool's runners that are not deleted: admission's count of unplaced
-- runners, the reconciler's runner list and the pool lists' counts.
CREATE INDEX IF NOT EXISTS runners_live_pool_idx ON runners(pool_id) WHERE deleted_at IS NULL;

-- Log streams still open: every reconcile pass closes the abandoned ones
-- under the write lock.
CREATE INDEX IF NOT EXISTS log_streams_incomplete_idx ON log_streams(updated_at) WHERE complete=0;
