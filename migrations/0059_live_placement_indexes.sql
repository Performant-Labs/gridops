-- Admission's pool count (`fleet::admission::MANAGED_RUNNER_COUNT`) runs once per
-- candidate machine inside its write transaction. 0058's index on intents
-- narrowed it to one pool's intents, but a busy pool keeps tens of thousands
-- of them (27k on a production fleet), so each count still took about 0.25-1 s
-- and held the write lock long enough for the API's writes to answer 503.
-- Only a handful of placements are unsettled at any time: the count now walks
-- these two partial indexes and looks each intent up by its key.

-- Placements not yet proven gone and excluded from delayed starts.
CREATE INDEX workload_placements_unsettled_idx ON workload_placements(intent_id)
 WHERE local_absence_proven_at IS NULL OR delayed_starts_excluded_at IS NULL;

-- Allocations still holding capacity.
CREATE INDEX capacity_allocations_held_idx ON capacity_allocations(placement_id)
 WHERE state != 'released';
