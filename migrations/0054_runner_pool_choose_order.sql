-- "Choose first" and "Choose last" runner pools (#310).
--
-- Among the pools that can take a job, first-marked pools are chosen before
-- unmarked ones, and last-marked pools only take the overflow. A pool is
-- never both, and an existing pool is neither, so a fleet nobody touched
-- keeps today's order. SQLite accepts a CHECK naming another column on
-- ADD COLUMN, so the table is not rebuilt.
ALTER TABLE runner_pools ADD COLUMN choose_first INTEGER NOT NULL DEFAULT 0;
ALTER TABLE runner_pools ADD COLUMN choose_last INTEGER NOT NULL DEFAULT 0 CHECK (NOT (choose_first AND choose_last));
