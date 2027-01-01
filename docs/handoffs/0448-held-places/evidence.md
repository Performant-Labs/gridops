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

- **Fact:** a runner is in service only with one of these statuses and no deletion, so the tests' `offline` runner must not count
  **Source:** `crates/gridops-core/src/per_run.rs:150-158`
  **Verbatim excerpt:**
  > macro_rules! runner_in_service {
  >     ($runner:literal) => {
  >         concat!(
  >             "(",
  >             $runner,
  >             ".deleted_at IS NULL AND ",
  >             $runner,
  >             ".status IN ('starting','online','idle','busy','paused','stopped'))"
  >         )

- **Fact:** a pool seeded without a maximum has 10, which the unreadable-count test reads back
  **Source:** `migrations/0001_initial.sql:108-108`
  **Verbatim excerpt:**
  > 	`max_count` integer DEFAULT 10 NOT NULL,

- **Fact:** the runners list's times, `unansweredSince` among them, are written as ISO strings with milliseconds
  **Source:** `crates/gridops-api/src/resources.rs:6659-6663`
  **Verbatim excerpt:**
  > fn iso_optional(value: Option<i64>) -> Option<String> {
  >     value
  >         .and_then(chrono::DateTime::from_timestamp_millis)
  >         .map(|date| date.to_rfc3339_opts(SecondsFormat::Millis, true))
  > }

- **Fact:** the sentence the pool-page tests wait for before they look at the notice
  **Source:** `src/features/fleet/runner-limit.ts:27-34`
  **Verbatim excerpt:**
  > export function runnerLimitText({ automatic, machines, maxCount, runnersWithoutPlace }: PoolCapacity): string {
  >   const places = machines.length > 0
  >     ? `Places: ${machines.map((machine) => `${machine.name} ${machine.places}`).join(", ")}.`
  >     : "No active machine has places for it.";
  >   const beyond = runnersWithoutPlace > 0
  >     ? ` ${automatic ? "The maximum includes" : "The pool has"} ${runnersWithoutPlace} ${runnersWithoutPlace === 1 ? "runner" : "runners"} beyond these places, such as on a machine that is draining.`
  >     : "";
  >   return `At most ${maxCount} ${maxCount === 1 ? "runner" : "runners"}, ${automatic ? "set by its machines" : "a fixed limit"}. ${places}${beyond}`;

- **Fact:** the pool's page shows the capacity block only while the pool has an enabled profile
  **Source:** `src/features/fleet/fleet-profile-section.tsx:326-326`
  **Verbatim excerpt:**
  >       {profile?.enabled ? <RunnerLimit poolId={poolId} /> : null}

- **Fact:** the reconciler's log line the runbook quotes for the limit (no test covers the runbook's text)
  **Source:** `crates/gridops-reconciler/src/unanswered.rs:416-416`
  **Verbatim excerpt:**
  >             tracing::warn!(pool = %pool.id, runner_id = %runner.id, runner = %runner.name, suspended = is_suspended, error = %error, "GitHub gives no answer about a fleet runner: limit reached; its place is no room for a run any more, and the runner stays");

- **Fact:** the two log lines for a removal that fails or does not answer, which the runbook quotes and paraphrases
  **Source:** `crates/gridops-reconciler/src/unanswered.rs:545-549`
  **Verbatim excerpt:**
  >             tracing::warn!(pool = %pool.id, runner_id = %runner.id, error = ?error, "GitHub did not remove the registration of a fleet runner it gives no answer about; keeping the runner");
  >             Ok(false)
  >         }
  >         Err(_) => {
  >             tracing::warn!(pool = %pool.id, runner_id = %runner.id, "GitHub did not say in time whether it removed the registration of a fleet runner; keeping the runner");

- **Fact:** the pool's Overview reads its runners from the runners list filtered by pool, so the browser tests' made-up list marks a runner there too
  **Source:** `src/features/operations/operations.functions.ts:205-205`
  **Verbatim excerpt:**
  >   api<PaginatedPage<Runner>>(`${paginatedUrl("/api/v1/runners", page)}${pool ? `&pool=${encodeURIComponent(pool)}` : ""}`);

- **Fact:** the pool's Overview draws the same row, without the pool's name
  **Source:** `src/routes/_app/runner-pools.$poolId.index.tsx:88-88`
  **Verbatim excerpt:**
  >               {group.runners.map((runner) => <RunnerRow key={runner.id} runner={runner} showPool={false} />)}

- **Fact:** from the `lg` window width on, the Overview's properties panel takes 296 px beside the list, so its rows are narrower than the Runners page's
  **Source:** `src/components/page.tsx:256-256`
  **Verbatim excerpt:**
  >   return <aside className={cn("w-full shrink-0 border-t border-border lg:w-[296px] lg:border-l lg:border-t-0", className)}><div className="space-y-6 p-4 lg:sticky lg:top-0">{children}</div></aside>;
