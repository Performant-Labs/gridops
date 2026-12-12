# Evidence: #363 (copy of gridops#352), host I/O pressure and disk latency

Facts in unchanged code that the change, or T's tests, rely on.

## F (Phase 6)

- **Fact:** The server digests a heartbeat as it re-serializes it, so a field that re-serialized as `null` or `[]` would change the digest of an older agent's resent heartbeat. This is why both new `ObservedSample` fields use `skip_serializing_if`.
  **Source:** `crates/gridops-core/src/fleet/registry/inventory.rs:986-990`
  **Verbatim excerpt:**
  > fn canonical_heartbeat_digest(request: &HeartbeatRequest) -> Result<String, InventoryError> {
  >     Ok(String::from(Sha256Digest::of(&serde_json::to_vec(
  >         request,
  >     )?)))
  > }

- **Fact:** A replayed heartbeat with the current sequence gets its receipt again only when its digest equals the stored one. Otherwise it is refused as a conflict.
  **Source:** `crates/gridops-core/src/fleet/registry/inventory.rs:277-280`, `:303`
  **Verbatim excerpt:**
  > if sequence_i64 <= session.current_heartbeat_sequence {
  >     if sequence_i64 == session.current_heartbeat_sequence
  >         && session.current_heartbeat_digest.as_deref() == Some(digest.as_str())
  >     {
  > ...
  >             return Err(InventoryError::HeartbeatConflict);

- **Fact:** `collect_live` takes a machine's live values from the latest root measurement that `host_live_reads` returns. That is the same read as `/fleet/hosts`' `latestRootMeasurement`, so `HostLiveStats.ioPressure` and `ioDisks` come from that one read, and the concern's busiest disk is taken from it too.
  **Source:** `crates/gridops-api/src/fleet/health_live.rs:180`
  **Verbatim excerpt:**
  > let measurement = read.latest_root_measurement.as_ref();

- **Fact:** The `io-pressure` window read is a range on this index, `(host_id, observed_at, id)`.
  **Source:** `migrations/0022_fleet_foundation.sql:389`
  **Verbatim excerpt:**
  > CREATE INDEX host_samples_host_time_idx ON host_samples(host_id,observed_at,id);

- **Fact:** An agent heartbeats at most every 15 s. This is the basis for the concern's 2-minute coverage slack: a gap that long means the agent is missing, not slow.
  **Source:** `crates/gridops-host-agent/src/supervisor.rs:49`
  **Verbatim excerpt:**
  > const MAX_HEARTBEAT: Duration = Duration::from_secs(15);

- **Fact:** The page keeps the order of tied concerns, so where the concern is pushed in `collect_live` matters. It goes after `disk:` and before `uncertain:`, as the oracle has it.
  **Source:** `docs/design/fleet-health.md:398-401`
  **Verbatim excerpt:**
  > **Order** (`merge_concerns(windowed, live)`): one concern per key (a live concern replaces a
  > windowed one with the same key), worst severity first (`critical`, `warning`, `info`), then the
  > oldest `since` first, with no `since` after every dated concern of its severity; ties keep their
  > order (windowed before live).
