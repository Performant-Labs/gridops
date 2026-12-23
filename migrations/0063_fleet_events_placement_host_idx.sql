-- #402: deleting a placement makes SQLite look for the rows that still
-- reference it, once per foreign key. Two of those keys are here
-- (`placement_id`, and `placement_id,host_id,target_id`), and without this
-- index one read every fleet event and the other every event of the machine,
-- for each deleted placement, under the write lock. `host_id` makes it match
-- two columns of the second key, so the planner never prefers the machine's
-- index (`host_id,kind,created_at`), which matches one.
--
-- 0063 to 0067 are one index (or a few on small tables) each, because
-- building an index holds the write lock while it reads its whole table: see
-- docs/disaster-recovery.md. `IF NOT EXISTS` lets an upgrade that was rolled
-- back keep the indexes and be repeated without building them again.
CREATE INDEX IF NOT EXISTS fleet_events_placement_host_idx ON fleet_events(placement_id,host_id)
 WHERE placement_id IS NOT NULL;
