# Evidence: #362 host I/O pressure and disk latency

Source facts the change relies on that live in unchanged code.

## F (Phase 6)

- **Fact:** A machine's root domain is its `host_resource_domains` row with no parent; the `io-pressure` concern's reads pick the root samples the same way.
  **Source:** `crates/gridops-core/src/fleet/registry/queries.rs:2467-2468`
  **Verbatim excerpt:**
  > let root_id: String = sqlx::query_scalar(
  >     "SELECT id FROM host_resource_domains WHERE host_id=? AND parent_domain_id IS NULL",

- **Fact:** `host-offline` (and "online") reads a machine's samples by `observed_at`, which the `io-pressure` run also orders by.
  **Source:** `crates/gridops-api/src/fleet/health_live.rs:99-100`
  **Verbatim excerpt:**
  > let recent: Option<i64> = sqlx::query_scalar(
  >     "SELECT MAX(observed_at) FROM host_samples WHERE host_id=? AND observed_at>=?",

- **Fact:** The inventory digest is computed over the serialized report, samples included, so a sample with no `io` must serialize with no `io` key for the digest of an older agent's report to stay the same.
  **Source:** `crates/gridops-core/src/fleet/registry/inventory.rs:921-922`
  **Verbatim excerpt:**
  > fn canonical_inventory_bytes(report: &InventoryReport) -> Result<Vec<u8>, InventoryError> {
  >     let mut value = serde_json::to_value(report)?;

- **Fact:** The agent calls `root_sample` for its inventory reports and its heartbeats, so an inventory refresh is followed at once by a heartbeat sample; the disk sampler therefore repeats the previous measurement for a reading less than 1 s after the last one.
  **Source:** `crates/gridops-host-agent/src/supervisor.rs:283`, `:341`, `:363`
  **Verbatim excerpt:**
  > vec![probe::root_sample(observed_at, (self.measure)()).map_err(internal)?],

- **Fact:** An existing agent test builds `Measurement` as a full struct literal, so a new `Measurement` field would break it. That is why `io` is read inside `root_sample` and not carried on `Measurement`.
  **Source:** `crates/gridops-host-agent/src/probe.rs:608-616`
  **Verbatim excerpt:**
  > let measurement = Measurement {
  >     cpu_total_millis: Some(2000),
  >     memory_total_mib: Some(1024),
  >     memory_used_mib: Some(512),
  >     cpu_used_millis: Some(1000),
  >     uptime_seconds: Some(60),
  >     disk_total_bytes: Some(1_000_000_000_000),
  >     disk_free_bytes: Some(400_000_000_000),
  > };

- **Fact:** The fake fleet health response must equal the OpenAPI example, so the example gains `"io": null` on every machine's `live`.
  **Source:** `crates/gridops-api/src/fleet/health_contract_tests.rs:29-45`
  **Verbatim excerpt:**
  > /// The `OpenAPI` example for `window`.
  > fn expected(window: &str) -> Result<Value> {
  > ...
  > async fn the_response_equals_the_openapi_example_for_each_window() -> Result<()> {
  >     let harness = Harness::new().await?;
  >     assert_eq!(expected("24h")?, fixture()?);
