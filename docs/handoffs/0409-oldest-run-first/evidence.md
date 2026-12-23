# Evidence: #409 oldest run first

Facts in unchanged code that the change relies on.

- **Fact:** GitHub refuses to remove a runner that runs a job, and the client reports that as `false`, not as removed.
  **Source:** `crates/gridops-core/src/github.rs:158-162`
  **Verbatim excerpt:**
  >             Some((StatusCode::UNPROCESSABLE_ENTITY, details))
  >                 if details.contains("running a job") =>
  >             {
  >                 Ok(false)
  >             }
- **Fact:** A runner GitHub refuses to remove is kept and marked busy, unless its container is already known to be gone: the last line behind the clean-up's own test.
  **Source:** `crates/gridops-reconciler/src/main.rs:3641`
  **Verbatim excerpt:**
  >                     Ok(false) if runner.status != "failed" => {
- **Fact:** A run known only from a job event has the event `unknown`, so it is an ordinary run until GitHub's own run event arrives.
  **Source:** `crates/gridops-api/src/webhooks.rs:898`
  **Verbatim excerpt:**
  >     .bind(string(job, "event").unwrap_or("unknown"))
- **Fact:** A later run event replaces the placeholder's event.
  **Source:** `crates/gridops-api/src/webhooks.rs:648`
  **Verbatim excerpt:**
  >           run_number=excluded.run_number,run_attempt=excluded.run_attempt,event=excluded.event,
- **Fact:** An event for a known job never changes when it was first recorded: `created_at` is not in the update.
  **Source:** `crates/gridops-api/src/webhooks.rs:747-751`
  **Verbatim excerpt:**
  >         ON CONFLICT(id) DO UPDATE SET status=excluded.status,conclusion=excluded.conclusion,
  >           runner_id=excluded.runner_id,runner_name=excluded.runner_name,
  >           runner_group_id=excluded.runner_group_id,runner_group_name=excluded.runner_group_name,
  >           labels=excluded.labels,started_at=excluded.started_at,
  >           completed_at=excluded.completed_at,updated_at=excluded.updated_at"#,
- **Fact:** The periodic sync marks a runner busy from the job that names it, so a missed `in_progress` event is made up for within a sync.
  **Source:** `crates/gridops-core/src/db.rs:232`
  **Verbatim excerpt:**
  >                 r#"UPDATE runners SET busy=1,status='busy',current_job_id=?,last_job_id=?,
- **Fact:** A machine's runner gets `registered_at` when its start is confirmed, not when it was asked for.
  **Source:** `crates/gridops-reconciler/src/fleet.rs:881`
  **Verbatim excerpt:**
  >             "UPDATE runners SET status='online',container_name=?,registered_at=?,last_heartbeat_at=?,updated_at=? WHERE id=? AND status='starting'",
- **Fact:** A start request no machine takes within 10 minutes is given up, for a per-run runner too.
  **Source:** `crates/gridops-reconciler/src/fleet.rs:573`
  **Verbatim excerpt:**
  >           WHERE i.status='queued' AND i.created_at<? AND r.status='starting'",
- **Fact:** The built-in host's status sync only looks at runners with a container, so a `starting` row without one is never ended by it. This is why the clean-up ends a lost start.
  **Source:** `crates/gridops-reconciler/src/main.rs:994-995`
  **Verbatim excerpt:**
  >         if let Some(container_id) = &runner.container_id {
  >             let docker_state = view
- **Fact:** Only stopped containers without a runner row are swept as orphans, so a lost start's container has to be looked for by the runner's id.
  **Source:** `crates/gridops-reconciler/src/main.rs:3862`
  **Verbatim excerpt:**
  >             matches!(runner.state.as_str(), "created" | "exited" | "dead")
- **Fact:** A run's jobs are read by an index that starts with the run id.
  **Source:** `migrations/0001_initial.sql:238`
  **Verbatim excerpt:**
  > CREATE INDEX `workflow_jobs_run_status_idx` ON `workflow_jobs` (`run_id`,`status`);--> statement-breakpoint
- **Fact:** The open jobs have a partial index of their own, which the ownership query now uses.
  **Source:** `migrations/0043_workflow_job_attempts.sql:31-32`
  **Verbatim excerpt:**
  > CREATE INDEX workflow_jobs_open_created_idx ON workflow_jobs (created_at, id)
  >   WHERE status<>'completed';
- **Fact:** The manager passes a token-registered runner exactly the labels in the request.
  **Source:** `crates/gridops-manager/src/main.rs:2797`
  **Verbatim excerpt:**
  >                     format!("GRIDOPS_RUNNER_LABELS={}", input.labels.join(",")),
- **Fact:** A pool being deleted is not loaded by a pass that starts later.
  **Source:** `crates/gridops-reconciler/src/main.rs:947`
  **Verbatim excerpt:**
  >           WHERE p.state != 'deleting'"#
- **Fact:** `PUT` refuses an empty `repositoryIds`, which `GET` returns for an organization pool; the documented steps leave it out.
  **Source:** `crates/gridops-core/src/models.rs:357`
  **Verbatim excerpt:**
  >             return Err("Choose between 1 and 1,000 unique repositories for the pool.".into());
- **Fact:** Job events only raise pools that autoscale, so a manual-mode pool gets nothing from a job event.
  **Source:** `crates/gridops-api/src/webhooks.rs:943`
  **Verbatim excerpt:**
  >         WHERE p.autoscaling_enabled=1 AND p.paused=0 AND (
- **Fact:** The scaler counts a job for an autoscaling pool only, so nothing is started for a job that only a manual-mode pool matches.
  **Source:** `crates/gridops-core/src/autoscaling.rs:731-733`
  **Verbatim excerpt:**
  >     fn scaler_counts(self) -> bool {
  >         matches!(self, Self::Scales | Self::CircuitOpen)
  >     }
- **Fact:** A pool's runners are found by an index that starts with the pool, which the plan test of the idle plain runners relies on.
  **Source:** `migrations/0047_gitlab.sql:161`
  **Verbatim excerpt:**
  > CREATE INDEX `runners_pool_status_idx` ON `runners` (`pool_id`,`status`);
- **Fact:** A pool action goes on without the runner manager when no runner of the pool has a container, which the pool-action test relies on.
  **Source:** `crates/gridops-api/src/resources.rs:4713-4716`
  **Verbatim excerpt:**
  >         Err(error) if known.iter().all(|runner| runner.container_id.is_none()) => {
  >             tracing::warn!(pool_id, error = ?error, "runner manager unavailable before first provision");
  >             json!({ "runners": [] })
  >         }
- **Fact:** A pool's detail says whether it autoscales; the documented listing command reads it there, since the pool list leaves it out.
  **Source:** `crates/gridops-api/src/resources.rs:1581`
  **Verbatim excerpt:**
  >         "autoscalingEnabled": pool.autoscaling_enabled,
- **Fact:** The Overview's five-minute warning is only about jobs a pool with autoscaling serves.
  **Source:** `crates/gridops-api/src/resources.rs:526-527`
  **Verbatim excerpt:**
  >     // Jobs no pool can run are named by their own alerts; this one is for jobs
  >     // a pool serves that are waiting for it to have capacity.
- **Fact:** The Overview counts a job only a manual-mode pool can run as manual, under that pool, not as waiting.
  **Source:** `crates/gridops-api/src/resources/overview_queue.rs:235-239`
  **Verbatim excerpt:**
  >         if let Some(pool) = manual.get(&job.id) {
  >             breakdown.manual += 1;
  >             *breakdown.by_pool.entry(pool.clone()).or_default() += 1;
  >             continue;
  >         }
- **Fact:** A pass removes the idle plain runners above the pool's desired count, which the maximum caps, so a pool above its maximum comes down without `make_room`.
  **Source:** `crates/gridops-reconciler/src/main.rs:1290`
  **Verbatim excerpt:**
  >     if active.len() > desired as usize {
- **Fact:** The web app scales a pool from the stored desired count it shows, so `scale` takes a number with the same meaning as that count (plain runners only, by the brief's decision 1).
  **Source:** `src/features/runner-pools/pool-actions.tsx:38`
  **Verbatim excerpt:**
  >           onSelect={() => void run({ action: () => control({ data: { action: "scale", poolId: pool.id, desiredCount: pool.desiredCount + 1 } }), success: `${pool.name} target raised to ${pool.desiredCount + 1}.` })}
- **Fact:** With the built-in host off, a pass retires only its Docker runners that have a container and are not busy, which the draining test's host-off case relies on.
  **Source:** `crates/gridops-reconciler/src/builtin_host.rs:51-55`
  **Verbatim excerpt:**
  >     !builtin_enabled
  >         && !runner.fleet
  >         && !runner.busy
  >         && runner.provider == "docker"
  >         && runner.container_id.is_some()
- **Fact:** The API's `reconcile` action marks a runner whose container the manager does not list as failed, and removes the failed ones, which the per-run `reconcile` test relies on.
  **Source:** `crates/gridops-api/src/resources.rs:4761`
  **Verbatim excerpt:**
  >                 "exited" | "dead" | "missing" => "failed",
- **Fact:** A pool that runs on machines only offers no built-in host platform, so it never owns a job that none of its machine platforms runs.
  **Source:** `crates/gridops-core/src/autoscaling.rs:78-80`
  **Verbatim excerpt:**
  >                   AND NOT EXISTS (SELECT 1 FROM pool_execution_profiles machines_only
  >                     WHERE machines_only.pool_id=candidate.id AND machines_only.enabled=1
  >                       AND machines_only.archived_at IS NULL AND machines_only.placement='machines')
- **Fact:** A machine counts as available only with a heartbeat in the last 45 seconds, so job ownership passes a silent machine's job on well before the ten-minute limit. The silent-machine tests assume it.
  **Source:** `crates/gridops-core/src/fleet/targets.rs:1754-1760`
  **Verbatim excerpt:**
  > pub async fn machine_available(pool: &SqlitePool, profile_id: &str) -> Result<bool, FleetError> {
  >     let now = crate::now_millis();
  >     Ok(
  >         sqlx::query_scalar(concat!("SELECT ", authorized_machine!()))
  >             .bind(profile_id)
  >             .bind(now - 45_000)
  >             .bind(now)
- **Fact:** The queue timeout is ten minutes in one place, for the give-up of a request and for a silent machine (the constant and its literal for SQL moved to the core crate in this change).
  **Source:** `crates/gridops-core/src/fleet/targets.rs:1526`
  **Verbatim excerpt:**
  > pub const QUEUE_TIMEOUT_MILLIS: i64 = crate::queue_timeout_millis!();
- **Fact:** A machine holds one runner prepared and not started at a time unless set otherwise. The merge-queue test relies on it.
  **Source:** `crates/gridops-core/src/fleet/admission.rs:54`
  **Verbatim excerpt:**
  > pub const DEFAULT_MAX_PENDING_PREPARES: i64 = 1;
- **Fact:** A refused admission names the full provider only for `host_capacity_exhausted`, so a `vm_slot_busy` refusal of Tart has no `full_provider`; the pass blocks by the new `provider` instead.
  **Source:** `crates/gridops-reconciler/src/main.rs:3152-3155`
  **Verbatim excerpt:**
  >             full_provider: host_capacity_exhausted(admission.reason.as_deref())
  >                 .then(|| provider.clone()),
  >             reason: admission.reason,
  >             provider: Some(provider),
- **Fact:** An unreachable Tart agent defers a start and is not a failure; the background-start test uses it.
  **Source:** `crates/gridops-reconciler/src/main.rs:4378-4381`
  **Verbatim excerpt:**
  >         // The Mac went to sleep, or its agent stopped, during the admission
  >         // or the start: the Mac is away, the pool's start is not broken
  >         // (#122). Counting it opened the pool's circuit after a few nights.
  >         "[tart_agent_unavailable]",
- **Fact:** Admission refuses a start request while the pool is at its maximum, so a request that only waits needs no place of its own in the pass's count.
  **Source:** `crates/gridops-core/src/fleet/admission.rs:1099-1101`
  **Verbatim excerpt:**
  >         .ok_or(FleetError::Invariant("pool count overflow"))?
  >         < max_count)
  > }
- **Fact:** A start that waits for one of the Mac's slots leaves no time to ask again, also while the circuit is open: such a pool is `waiting` and asks on every pass.
  **Source:** `crates/gridops-reconciler/src/main.rs:4426-4430`
  **Verbatim excerpt:**
  >     let retry_after_ms = if in_tart_line(reason, full_provider) {
  >         None
  >     } else {
  >         Some(30_000)
  >     };
- **Fact:** A runner has one placement per generation, found by an index that starts with the runner's id; the silent-machine rule joins on it.
  **Source:** `migrations/0022_fleet_foundation.sql:259`
  **Verbatim excerpt:**
  >   UNIQUE (workload_id,generation),
- **Fact:** Admission counts a pool's placements by what has not been proved gone, whatever the runner's row says (the second half of the statement adds proven placements that still hold an allocation). The place-count and built-in-host tests rely on it.
  **Source:** `crates/gridops-core/src/fleet/admission.rs:1053-1058`
  **Verbatim excerpt:**
  > pub(crate) const MANAGED_RUNNER_COUNT: &str = "SELECT
  >       (SELECT COUNT(*)
  >          FROM workload_placements p INDEXED BY workload_placements_unsettled_idx
  >         CROSS JOIN workload_intents i ON i.id=p.intent_id
  >         WHERE (p.local_absence_proven_at IS NULL OR p.delayed_starts_excluded_at IS NULL)
  >           AND i.pool_id=?1 AND i.kind='ci_runner')
- **Fact:** A start not confirmed within five minutes makes the placement `uncertain`. The unconfirmed-start tests set that state directly, with the call the pass uses.
  **Source:** `crates/gridops-reconciler/src/fleet.rs:865-872`
  **Verbatim excerpt:**
  >         let stuck = placement::command_state(&app.database, placement.id, "start_runner")
  >             .await?
  >             .is_some_and(|(state, issued)| {
  >                 matches!(state.as_str(), "cancelled") || issued < now_millis() - 5 * 60_000
  >             });
  >         if stuck {
  >             placement::set_state(&app.database, placement.id, "starting", "uncertain").await?;
  >         }
- **Fact:** The pass removes a pool's failed runner rows, so a failed row may read as deleted a pass later.
  **Source:** `crates/gridops-reconciler/src/main.rs:1043-1048`
  **Verbatim excerpt:**
  >         .filter(|runner| runner.status == "failed")
  >         .collect::<Vec<_>>();
  >     for runner in &failed {
  >         delete_runner(app, view, pool, runner).await?;
  >     }
- **Fact:** Recovering a machine gives it a new epoch and leaves it paused. The earlier-epoch test of a silent machine changes the epoch and clears the authority, then either leaves it so or delivers the inventory.
  **Source:** `crates/gridops-core/src/fleet/registry/mod.rs:601-602`
  **Verbatim excerpt:**
  >                 "UPDATE fleet_hosts SET epoch=?,revision=revision+1,enrollment_state='pending',
  >                  lifecycle_state='paused',integrity_state='unverified',
- **Fact:** Any change of a machine's epoch clears its inventory, so a test that raises `epoch` alone leaves a machine without one.
  **Source:** `migrations/0023_fleet_authority_inventory.sql:22-31`
  **Verbatim excerpt:**
  > AFTER UPDATE OF epoch,agent_session_id,boot_id,authority_incarnation ON fleet_hosts
  > WHEN NEW.epoch IS NOT OLD.epoch
  >   OR NEW.agent_session_id IS NOT OLD.agent_session_id
  >   OR NEW.boot_id IS NOT OLD.boot_id
  >   OR NEW.authority_incarnation IS NOT OLD.authority_incarnation
  > BEGIN
  >   UPDATE fleet_hosts SET inventory_complete=0,last_inventory_at=NULL,
  >     inventory_epoch=NULL,inventory_session_id=NULL,inventory_boot_id=NULL
  >   WHERE id=NEW.id;
  > END;
- **Fact:** The server gives a machine work authority only with a complete inventory of its current session, so an active machine with authority and no inventory does not occur. The earlier-epoch test covers the two states that do.
  **Source:** `crates/gridops-core/src/fleet/registry/inventory.rs:1148-1151`
  **Verbatim excerpt:**
  >             "UPDATE fleet_hosts SET authority_expires_at=CASE WHEN ? THEN ? ELSE NULL END
  >               WHERE id=? AND agent_session_id=?
  >                 AND (NOT ? OR (enrollment_state='approved' AND lifecycle_state IN ('active','draining')
  >                      AND integrity_state='verified' AND inventory_complete=1 AND inventory_session_id=?))",
- **Fact:** Admission takes a machine only with an inventory of its current epoch; queue ownership (`fleet_authorized_backends!`) asks for work authority alone.
  **Source:** `crates/gridops-core/src/fleet/admission.rs:789-789`
  **Verbatim excerpt:**
  >             AND h.inventory_epoch=h.epoch
- **Fact:** Pausing a machine clears its work authority and leaves its heartbeat alone. The paused-machine test sets the same two columns.
  **Source:** `crates/gridops-core/src/fleet/registry/mod.rs:935-938`
  **Verbatim excerpt:**
  >         sqlx::query(
  >             "UPDATE fleet_hosts SET lifecycle_state=?,revision=revision+1,updated_at=?,
  >                authority_expires_at=CASE WHEN ? IN ('active','draining') THEN authority_expires_at ELSE NULL END
  >              WHERE id=? AND revision=?",
- **Fact:** A pass admits waiting requests before it reconciles any pool, so a request left in the queue takes a place that came free before the pass can ask for a run. This is why the requests behind a waiting run are withdrawn as soon as it waits.
  **Source:** `crates/gridops-reconciler/src/fleet.rs:441-443`
  **Verbatim excerpt:**
  > pub(super) async fn tick(app: &Reconciler) -> Result<()> {
  >     let service = FleetService::new(app.database.clone());
  >     service.admit_queued(&Principal::Reconciler, 100).await?;
- **Fact:** A machine without live work authority is issued no command, a cleanup included, so a runner removed there frees nothing.
  **Source:** `crates/gridops-core/src/fleet/placement.rs:551`
  **Verbatim excerpt:**
  >         Some(row) if !row.get::<bool, _>("authorized") => Err(IssueRefusal::NoAuthority),
- **Fact:** Waiting requests of a pool are found by an index on the status and the pool, which the new reads of plain requests use.
  **Source:** `migrations/0022_fleet_foundation.sql:234`
  **Verbatim excerpt:**
  > CREATE INDEX workload_intents_queue_idx ON workload_intents(status,pool_id,profile_id,created_at,id);
- **Fact:** A start that failed sets the pool's own pause and ends the wait shown before it, so a deferral of the same pass is only told of beside it.
  **Source:** `crates/gridops-reconciler/src/main.rs:4581-4583`
  **Verbatim excerpt:**
  >     // A start that failed ends any wait before it: the pause now is the
  >     // failure's, and the pool is shown backing off or blocked.
  >     set_pool_wait_reason(database, &pool.id, None).await?;
- **Fact:** The manager keeps a pool in the Mac's line only while it asks on every pass, so a pool whose macOS run waits has to go on asking for admission, warm runner or not.
  **Source:** `crates/gridops-manager/src/vm_slots.rs:118-119`
  **Verbatim excerpt:**
  >         self.waiters
  >             .retain(|waiter| round.saturating_sub(waiter.last_round) < 2);
- **Fact:** An admission the manager grants takes the pool out of that line, so it is used for the start and not asked for twice.
  **Source:** `crates/gridops-manager/src/vm_slots.rs:135-137`
  **Verbatim excerpt:**
  >         if index < free {
  >             self.waiters.remove(index);
  >             SlotDecision::Admit
- **Fact:** The manager gives a granted admission back by itself after five minutes, so one GridOps failed to release holds a slot no longer than that.
  **Source:** `crates/gridops-manager/src/main.rs:1517-1517`
  **Verbatim excerpt:**
  >             expires_at: Instant::now() + Duration::from_mins(5),
- **Fact:** `GET /v1/vm-slots` reports the free slots from the same count admission uses.
  **Source:** `crates/gridops-manager/src/vm_slots.rs:340-342`
  **Verbatim excerpt:**
  >             "limit": limit,
  >             "inUse": in_use,
  >             "free": limit.saturating_sub(in_use),
- **Fact:** Only a Tart VM takes one of the Mac's slots; a native macOS runner takes none.
  **Source:** `crates/gridops-manager/src/main.rs:598-600`
  **Verbatim excerpt:**
  >     fn needs_vm_slot(&self) -> bool {
  >         self.provider == "tart" && self.runtime.as_deref() != Some("native")
  >     }
- **Fact:** A start that waits in the Mac's line sets no pause, so the pool asks again on the next pass.
  **Source:** `crates/gridops-reconciler/src/main.rs:4426-4430`
  **Verbatim excerpt:**
  >     let retry_after_ms = if in_tart_line(reason, full_provider) {
  >         None
  >     } else {
  >         Some(30_000)
  >     };
- **Fact:** A capacity admission is given back with `DELETE /v1/admissions/{leaseId}`. The test of a warm runner on a machine reads that request from the stand-in manager.
  **Source:** `crates/gridops-reconciler/src/main.rs:4353-4364`
  **Verbatim excerpt:**
  > async fn release_runner_capacity(app: &Reconciler, lease_id: &str) {
  >     if let Err(error) = manager_request::<Value>(
  >         app,
  >         Method::DELETE,
  >         &format!("v1/admissions/{lease_id}"),
  >         None,
  >     )
  >     .await
  >     {
  >         tracing::warn!(lease_id, error = ?error, "could not release runner capacity reservation");
  >     }
  > }
- **Fact:** A pass of one pool that ends on an error is recorded as `Pool reconciliation failed`. The test of an uncounted later error reads that event to see that the pass ended on it.
  **Source:** `crates/gridops-reconciler/src/main.rs:763-769`
  **Verbatim excerpt:**
  >         if let Err(error) = pass.await {
  >             tracing::error!(pool_id = %pool.id, pool = %pool.name, error = ?error, "pool reconciliation failed");
  >             system_event(
  >                 app,
  >                 Some(&pool.id),
  >                 "error",
  >                 "Pool reconciliation failed",
- **Fact:** The machines a platform's start can go to are only those that take work now, and the same read says whether one has room.
  **Source:** `crates/gridops-core/src/fleet/targets.rs:1803-1808`
  **Verbatim excerpt:**
  >     let mut room = Room::load(pool, std::slice::from_ref(profile)).await?;
  >     for backends in &mut room.backends {
  >         backends.retain(|(machine, _)| machines.contains(machine));
  >     }
  >     let has_room = room.slots(0) > 0;
  >     Ok((machines, has_room))
- **Fact:** A Linux platform is served by the built-in host only if the pool has the Docker provider. Without it, its starts go to machines alone: the routing test's cases with a `tart`-only host use this.
  **Source:** `crates/gridops-reconciler/src/fleet.rs:263-267`
  **Verbatim excerpt:**
  >     match profile.input.execution_os {
  >         ExecutionOs::Linux => has("docker") && gridops_core::runner_arch_label() == host_arch,
  >         ExecutionOs::Macos => has("tart") && profile.input.architecture == Architecture::Arm64,
  >         ExecutionOs::Windows => false,
  >     }
- **Fact:** Whether a machine is ready for a start does not look at room: a full machine with no request waiting on it counts as ready. The routing test's `machine full` cases rely on the room check that follows.
  **Source:** `crates/gridops-core/src/fleet/targets.rs:1739-1742`
  **Verbatim excerpt:**
  >     Ok(sqlx::query_scalar(concat!(
  >         "SELECT NOT EXISTS (SELECT 1 FROM workload_intents WHERE pool_id=? AND profile_id=? AND status='queued') AND ",
  >         authorized_machine!()
  >     ))
