-- #477: since when a platform of a pool waits for room on a machine. Its start
-- requests can't tell: each is given up after ten minutes and made anew. A row
-- begins with a request refused for lack of room, and goes when one is placed,
-- when nobody asked for 30 minutes, or with the platform. `seen_at` is when a
-- request was last seen waiting. `held_host_id` is the machine kept for the
-- platform: set on one row at most, and only after an hour of waiting.
CREATE TABLE fleet_room_waits (
  profile_id TEXT NOT NULL,
  pool_id TEXT NOT NULL,
  waiting_since INTEGER NOT NULL,
  seen_at INTEGER NOT NULL,
  held_host_id TEXT REFERENCES fleet_hosts(id),
  PRIMARY KEY (profile_id,pool_id),
  FOREIGN KEY (profile_id,pool_id) REFERENCES pool_execution_profiles(id,pool_id) ON DELETE CASCADE
) STRICT;
CREATE INDEX fleet_room_waits_held_host_idx ON fleet_room_waits(held_host_id);
