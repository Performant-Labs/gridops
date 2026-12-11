-- Admission's capacity check counts a pool's CI-runner placements through
-- their intents (`fleet::admission::MANAGED_RUNNER_COUNT`) once per candidate
-- machine, inside its write transaction. With no index on `pool_id` it scanned
-- every intent ever made (48k on a production fleet, 0.15-0.45 s each under
-- load), and those scans held the write lock long enough for the API's own
-- writes to hit `busy_timeout` and answer 503.
CREATE INDEX workload_intents_pool_kind_idx ON workload_intents(pool_id, kind);
