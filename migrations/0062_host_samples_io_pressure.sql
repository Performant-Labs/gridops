-- A host sample's I/O pressure and the disks behind Docker and the runner
-- workspaces (#363, gridops#352).
--
-- The six PSI values of `/proc/pressure/io` (`some` and `full`, averaged over
-- 10 s, 60 s and 300 s) are in hundredths of a percent. The disks are the
-- agent's `io_disks`, as a JSON array of `{device, await_micros,
-- util_basis_points}` in the agent's order. Every column is NULL for a sample
-- without them (an older agent's, a kernel without PSI): unknown, never a 0
-- that would read as "no pressure". Nullable columns with no default change
-- only the schema; the table is not rewritten, and retention prunes them with
-- their rows.
ALTER TABLE host_samples ADD COLUMN io_some_avg10_basis_points INTEGER CHECK (io_some_avg10_basis_points BETWEEN 0 AND 10000);
ALTER TABLE host_samples ADD COLUMN io_some_avg60_basis_points INTEGER CHECK (io_some_avg60_basis_points BETWEEN 0 AND 10000);
ALTER TABLE host_samples ADD COLUMN io_some_avg300_basis_points INTEGER CHECK (io_some_avg300_basis_points BETWEEN 0 AND 10000);
ALTER TABLE host_samples ADD COLUMN io_full_avg10_basis_points INTEGER CHECK (io_full_avg10_basis_points BETWEEN 0 AND 10000);
ALTER TABLE host_samples ADD COLUMN io_full_avg60_basis_points INTEGER CHECK (io_full_avg60_basis_points BETWEEN 0 AND 10000);
ALTER TABLE host_samples ADD COLUMN io_full_avg300_basis_points INTEGER CHECK (io_full_avg300_basis_points BETWEEN 0 AND 10000);
ALTER TABLE host_samples ADD COLUMN io_disks_json TEXT CHECK (io_disks_json IS NULL OR (json_valid(io_disks_json) AND json_type(io_disks_json) = 'array'));
