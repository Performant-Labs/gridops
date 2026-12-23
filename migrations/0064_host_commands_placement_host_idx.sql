-- #402: the check that no command references a deleted placement compares
-- `placement_id,host_id,backend_id,host_epoch`. The planner served it from
-- `host_commands_host_kind_issued_idx`, which reads every command of the
-- machine per deleted placement, and not from `host_commands_placement_idx`
-- (`placement_id,kind`), which matches no more of the key. This one matches
-- two columns of it, so it is always the narrower choice. The old index
-- stays: it answers the per-placement lookups by `kind`.
CREATE INDEX IF NOT EXISTS host_commands_placement_host_idx ON host_commands(placement_id,host_id)
 WHERE placement_id IS NOT NULL;
