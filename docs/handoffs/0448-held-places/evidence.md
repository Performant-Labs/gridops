# Evidence: #448, facts in unchanged code

- **Fact:** one placement gets a capacity allocation for each resource domain on its path, so rows must not be counted as runners
  **Source:** `crates/gridops-core/src/fleet/admission.rs:1583-1589`
  **Verbatim excerpt:**
  >     let path = domain_path(tx, &candidate.domain_id, &candidate.host_id).await?;
  >     let mut allocation_ids = Vec::with_capacity(path.len());
  >     for domain in path {
  >         let allocation_id = new_id::<AllocationId>()?;
  >         allocation_ids.push(allocation_id.to_string());
  >         sqlx::query(
  >             "INSERT INTO capacity_allocations

- **Fact:** the idle, in-service, marked runners were already selected this way; the new rule adds the held allocation
  **Source:** `crates/gridops-core/src/per_run.rs:333-338`
  **Verbatim excerpt:**
  > pub const UNANSWERED_RUNNERS: &str = concat!(
  >     "SELECT r.id FROM runners r WHERE r.pool_id=? AND ",
  >     crate::runner_in_service!("r"),
  >     " AND r.busy=0 AND ",
  >     crate::github_gives_no_answer!("r")
  > );

- **Fact:** a marked runner's `runner.github_answered` is recorded when GitHub answers again, which ends the mark
  **Source:** `crates/gridops-reconciler/src/unanswered.rs:324-330`
  **Verbatim excerpt:**
  >         tracing::info!(pool = %pool.id, runner_id = %runner.id, "GitHub answers again about a fleet runner; its place counts again");
  >         runner_event(
  >             &app.database,
  >             Some(&pool.id),
  >             Some(&runner.id),
  >             "info",
  >             GITHUB_ANSWERS_AGAIN_EVENT,

- **Fact:** looking up a runner's events by name and time uses an index
  **Source:** `migrations/0036_runner_start_timing.sql:13-13`
  **Verbatim excerpt:**
  > CREATE INDEX runner_events_runner_idx ON runner_events(runner_id,event,created_at);

- **Fact:** looking up a placement's held allocations uses an index
  **Source:** `migrations/0059_live_placement_indexes.sql:14-15`
  **Verbatim excerpt:**
  > CREATE INDEX capacity_allocations_held_idx ON capacity_allocations(placement_id)
  >  WHERE state != 'released';

- **Fact:** the dashboard's Activity list shows event names through the same `humanizeEvent`
  **Source:** `src/routes/_app/index.tsx:534-534`
  **Verbatim excerpt:**
  >       <span className="min-w-0 flex-1 font-medium text-foreground [overflow-wrap:anywhere] sm:max-w-[45%] sm:flex-none sm:shrink-0 sm:truncate">{humanizeEvent(item.event)}</span>

- **Fact:** CI runs clippy with the one lint allowed that untouched files fail
  **Source:** `.github/workflows/ci.yml:246-246`
  **Verbatim excerpt:**
  >         run: cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl
