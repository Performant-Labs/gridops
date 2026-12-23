-- #402: deleting a pool finds its runner events by `pool_id`, which scanned
-- every runner event. With `created_at` the index also gives the pool page
-- its events newest first without sorting them.
CREATE INDEX IF NOT EXISTS runner_events_pool_idx ON runner_events(pool_id,created_at)
 WHERE pool_id IS NOT NULL;
