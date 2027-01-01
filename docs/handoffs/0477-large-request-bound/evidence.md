# Evidence for #477: facts in code this change does not touch

- **Fact:** a request that no machine takes is given up once it is older than the queue timeout, so its own age can't show an hour of waiting
  **Source:** `crates/gridops-reconciler/src/fleet.rs:1059-1064`
  **Verbatim excerpt:**
  >     let stale = sqlx::query(
  >         "SELECT i.id,i.workload_id FROM workload_intents i JOIN runners r ON r.id=i.workload_id
  >            JOIN fleet_operations made ON made.id=i.id
  >           WHERE i.status='queued' AND made.created_at<? AND r.status='starting'",
  >     )
  >     .bind(now_millis() - QUEUE_TIMEOUT_MILLIS)

- **Fact:** the queue timeout is ten minutes
  **Source:** `crates/gridops-core/src/fleet/targets.rs:1685-1689`
  **Verbatim excerpt:**
  > macro_rules! queue_timeout_millis {
  >     () => {
  >         600_000
  >     };
  > }

- **Fact:** the server's connections wait up to 5 s for a lock, unless SQLite refuses the write at once
  **Source:** `crates/gridops-core/src/db.rs:53-53`
  **Verbatim excerpt:**
  >         .busy_timeout(Duration::from_secs(5))

- **Fact:** a placement's snapshot says whether its runner is persistent; this is what `PERSISTENT_ALLOCATIONS` reads
  **Source:** `crates/gridops-core/src/fleet/admission.rs:1619-1623`
  **Verbatim excerpt:**
  >     let snapshot = json!({
  >         "runtime_kind": candidate.runtime_kind,
  >         "execution_os": candidate.execution_os,
  >         "architecture": candidate.architecture,
  >         "mode": candidate.mode,

- **Fact:** the queued requests of a platform are found through an index over status, pool and platform
  **Source:** `migrations/0022_fleet_foundation.sql:234-234`
  **Verbatim excerpt:**
  > CREATE INDEX workload_intents_queue_idx ON workload_intents(status,pool_id,profile_id,created_at,id);

- **Fact:** requests refer to their platform by the same composite key as the new table
  **Source:** `migrations/0022_fleet_foundation.sql:230-230`
  **Verbatim excerpt:**
  >   FOREIGN KEY (profile_id,pool_id) REFERENCES pool_execution_profiles(id,pool_id),

- **Fact:** a machine takes one runner prepared and not started unless it says otherwise, which the tests of a busy machine set or rely on
  **Source:** `crates/gridops-core/src/fleet/admission.rs:58`
  **Verbatim excerpt:**
  > pub const DEFAULT_MAX_PENDING_PREPARES: i64 = 1;

- **Fact:** a slice tries waiting requests by rank, then by their turn in the pool, then by age; `ask_before_all` in the tests relies on it
  **Source:** `crates/gridops-core/src/fleet/admission.rs:237-239`
  **Verbatim excerpt:**
  >           ORDER BY turn,i.created_at,i.id
  >           LIMIT ?2) waits
  >        ORDER BY rank,turn,created_at,id"

- **Fact:** a machine whose capabilities can't be read refuses with `capability_unverified`
  **Source:** `crates/gridops-core/src/fleet/admission.rs:1034-1038`
  **Verbatim excerpt:**
  >     };
  >     let Ok(capabilities) = BackendCapabilities::parse(candidate.capabilities_json.as_bytes())
  >     else {
  >         return Ok(Some("capability_unverified"));
  >     };

- **Fact:** candidates are tried with shared machines last, then by free CPU, then by id
  **Source:** `crates/gridops-core/src/fleet/admission.rs:1203-1205`
  **Verbatim excerpt:**
  >           -- A machine other platforms also run on goes last, so it stays free
  >           -- for work that may have nowhere else to go; then the roomiest.
  >           ORDER BY other_platforms,free_cpu_millis DESC,h.id,b.id"

- **Fact:** a fix sandbox does not count against the pool's maximum
  **Source:** `crates/gridops-core/src/fleet/admission.rs:1430-1432`
  **Verbatim excerpt:**
  >     if intent.kind != WorkloadKind::CiRunner.as_str() {
  >         return Ok(true);
  >     }

- **Fact:** a pool deletion deletes the pool's platforms, so their waits go by the cascade
  **Source:** `crates/gridops-core/src/fleet/targets.rs:1353`
  **Verbatim excerpt:**
  >     &[delete_rows!("pool_execution_profiles", "pool_id=?1")],

- **Fact:** machines are never deleted, so `held_host_id` needs no delete action
  **Source:** `crates/gridops-core/tests/fleet_schema.rs:865`
  **Verbatim excerpt:**
  >     rejected(&db.pool, "DELETE FROM fleet_hosts").await;

- **Fact:** the base fixture has a placement of its own on the first machine that is settled, so it is not among that machine's running small runners
  **Source:** `crates/gridops-core/src/fleet/admission_tests.rs:3731-3733`
  **Verbatim excerpt:**
  >         "UPDATE workload_placements
  >             SET local_absence_proven_at=?,delayed_starts_excluded_at=?,state='cleaned',updated_at=?
  >           WHERE id=?",
