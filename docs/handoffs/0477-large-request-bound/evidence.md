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
