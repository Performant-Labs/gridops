-- #502: how large a pool's in-memory `/tmp` (#394) may get, in MiB. NULL for a
-- pool that never set a size: it keeps the 1024 MiB every pool had before.
-- Whether the pool has it on stays in its profiles' `config_json`.
ALTER TABLE runner_pools ADD COLUMN in_memory_tmp_mib INTEGER CHECK (in_memory_tmp_mib > 0);
