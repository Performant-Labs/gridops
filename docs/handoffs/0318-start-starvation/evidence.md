# Evidence: #318 Start commands starve behind slow prepares

Source facts the change and its tests rely on that live in unchanged code.

## F (Phase 6)

- **Fact:** the API's long poll asks the registry again every 500 ms until a command is there or the wait is up, so a start inserted by the reconciler (another process) while the agent waits is handed out within about half a second.
  **Source:** `crates/gridops-api/src/fleet/commands.rs:24` and `:49-57`
  **Verbatim excerpt:**
  > const POLL_STEP: Duration = Duration::from_millis(500);
  >
  >     loop {
  >         let commands = service
  >             .poll_commands(agent.authenticated(), body.authority_session_id)
  >             .await
  >             .map_err(|error| context.registry_error(&error))?;
  >         if !commands.is_empty() || tokio::time::Instant::now() + POLL_STEP > deadline {
  >             return Ok(Json(PollResponse { commands }));
  >         }
  >         tokio::time::sleep(POLL_STEP).await;

- **Fact:** the agent asks for one command per poll.
  **Source:** `crates/gridops-host-agent/src/client.rs:166`
  **Verbatim excerpt:**
  > "authority_session_id": session, "wait_ms": 25_000, "limit": 1,

- **Fact:** the agent posts a command's result and only then goes on (polls again), so it takes the next command right after the result, before the reconciler can issue the start for it. This is why the default prepare cap counts `registering` placements as well as `preparing` ones.
  **Source:** `crates/gridops-host-agent/src/supervisor.rs:503-511`
  **Verbatim excerpt:**
  > Ok(result) => {
  >     let latest = authority.borrow().credential.clone();
  >     self.client
  >         .post_result(context.host_id, &latest, &result)
  >         .await?;
  >     self.journal
  >         .delivered(result.command_id)
  >         .await
  >         .map_err(internal)?;

- **Fact:** a successful prepare moves its placement to `registering`, the state the start step reads and the prepare cap counts.
  **Source:** `crates/gridops-core/src/fleet/registry/commands.rs:353`
  **Verbatim excerpt:**
  > (CommandOutcome::Succeeded { .. }, "prepare_environment") => "registering",

- **Fact:** issuing a start marks the placement `starting`, which takes it out of the prepare cap's count.
  **Source:** `crates/gridops-core/src/fleet/placement.rs:530-543`
  **Verbatim excerpt:**
  > pub async fn mark_starting(
  >     pool: &SqlitePool,
  >     placement: PlacementId,
  >     runner_id: &str,
  > ) -> Result<(), FleetError> {
  >     sqlx::query(
  >         "UPDATE workload_placements SET state='starting',runner_id=?,updated_at=? WHERE id=?",
  >     )

- **Fact:** the scaler reads a queued intent for the pool and platform as "the machines are full", so a runner held back by the cap needs no change there.
  **Source:** `crates/gridops-core/src/fleet/targets.rs:1442`
  **Verbatim excerpt:**
  > "SELECT NOT EXISTS (SELECT 1 FROM workload_intents WHERE pool_id=? AND profile_id=? AND status='queued') AND ",

- **Fact:** a runner queued longer than 10 minutes is given up by the reconciler, so a runner held by the cap is only "not lost" while prepares clear within that time.
  **Source:** `crates/gridops-reconciler/src/fleet.rs:42`
  **Verbatim excerpt:**
  > const QUEUE_TIMEOUT_MILLIS: i64 = 10 * 60_000;

- **Fact:** every `fleet.command.*` event, the new `fleet.command.undelivered` included, shows in the host's event feed as a command change.
  **Source:** `crates/gridops-core/src/fleet/registry/queries.rs:1813`
  **Verbatim excerpt:**
  > value if value.starts_with("fleet.command.") => HostEventKindV1::CommandChanged,

- **Fact:** the `docker` child is killed when its time limit drops the future, so a registry check or pull that hangs does not outlive its limit.
  **Source:** `crates/gridops-host-agent/src/docker.rs:2353`
  **Verbatim excerpt:**
  > .kill_on_drop(true)

### F, S-rework round (start retry wait)

- **Fact:** the pass that still retries a refused registration without the worker's wait runs every `reconcileIntervalSeconds`, 30 s unless set.
  **Source:** `crates/gridops-reconciler/src/main.rs:526`
  **Verbatim excerpt:**
  > let interval = setting_i64(&reconciler.database, "reconcileIntervalSeconds", 30)

- **Fact:** a GitLab registration that fails does not stay `registering` to be retried: `fleet_material` fails the runner and abandons the placement, and returns no error.
  **Source:** `crates/gridops-reconciler/src/gitlab_lifecycle.rs:616-622`
  **Verbatim excerpt:**
  > let created = match register(app, &placement.pool_id, &connection, &placement.workload_id).await
  > {
  >     Ok(created) => created,
  >     Err(error) => {
  >         fail_unstarted(app, placement, &error.to_string()).await?;
  >         return Ok(None);
  >     }

- **Fact:** `fail_unstarted` ends by abandoning the placement, so it leaves `registering` and its retry note is cleared.
  **Source:** `crates/gridops-reconciler/src/gitlab_lifecycle.rs:725-729`
  **Verbatim excerpt:**
  > placement::abandon_unstarted(
  >     &app.database,
  >     placement.id,
  >     &PlacementFailure::runner_removed_before_start("failed"),
  > )
