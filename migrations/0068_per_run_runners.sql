-- #409: runners registered for one workflow run.
--
-- `per_run_runners` turns on, per pool, the order in which runs are served and
-- the clean-up of idle per-run runners. It is off for every existing pool.
ALTER TABLE runner_pools ADD COLUMN per_run_runners INTEGER NOT NULL DEFAULT 0;
-- The run a runner was registered for and the label it was given, both NULL for
-- a plain runner. The label is kept because a machine's runner is registered in
-- a later pass than the one that records it, and a run may ask for two pools'
-- labels, so the run alone does not give it back.
ALTER TABLE runners ADD COLUMN target_run_id INTEGER;
ALTER TABLE runners ADD COLUMN target_run_label TEXT;
-- A run's runners on the way are counted in the statement that records a
-- runner, under the write lock. No existing runner has a run, so the index
-- starts empty; building it reads `runners` once.
CREATE INDEX IF NOT EXISTS runners_target_run_idx ON runners(target_run_id,status)
 WHERE target_run_id IS NOT NULL;
