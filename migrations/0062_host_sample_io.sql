-- #362 (gridops#352): a host sample's I/O. `io` is the agent's `ObservedIo`
-- as JSON (its pressure from `/proc/pressure/io` and the await and
-- utilisation of the disks behind Docker and the runner workspaces), NULL
-- for a sample without it (an older agent's). `io_full_avg300` copies its
-- `full avg300`, in hundredths of a percent, so fleet health's `io-pressure`
-- concern reads a column, not JSON; NULL where the sample has no pressure.
-- Nullable ADD COLUMNs change only the schema: the table is not rewritten.
ALTER TABLE host_samples ADD COLUMN io TEXT CHECK (io IS NULL OR json_valid(io));
ALTER TABLE host_samples ADD COLUMN io_full_avg300 INTEGER CHECK (io_full_avg300 BETWEEN 0 AND 10000);
