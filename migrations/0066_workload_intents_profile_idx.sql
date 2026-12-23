-- #402: unlinking a target from a pool's platform checks that no intent uses
-- the pair, which scanned every intent ever made.
CREATE INDEX IF NOT EXISTS workload_intents_profile_target_idx ON workload_intents(profile_id,target_id);
