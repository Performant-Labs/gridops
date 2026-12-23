-- #402: the remaining lookups of a pool's deletion that scanned their table.
CREATE INDEX IF NOT EXISTS adoption_operations_profile_idx ON adoption_operations(profile_id);
CREATE INDEX IF NOT EXISTS adoption_operations_replacement_idx ON adoption_operations(replacement_placement_id)
 WHERE replacement_placement_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS gitlab_jobs_pool_idx ON gitlab_jobs(pool_id)
 WHERE pool_id IS NOT NULL;
