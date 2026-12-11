# Evidence: #316 An uncertain placement deadlocks its host

Source facts in code this change does not touch, which the change or T's tests rely on.

## Phase 5 (F)

- **Fact:** A cleanup's `Cleaned` answer is the only success that releases a placement. It records the absence proof and frees the capacity through the shared `release` helper, and the placement becomes `cleaned`.
  **Source:** `crates/gridops-core/src/fleet/registry/commands.rs:366-372`
  **Verbatim excerpt:**
  > ```
  >         (CommandOutcome::Succeeded { evidence }, "cleanup") => {
  >             if matches!(evidence.as_ref(), SuccessEvidence::Cleaned { .. }) {
  >                 release(tx, placement_id, now).await?;
  >                 "cleaned"
  >             } else {
  >                 return Ok(());
  >             }
  > ```

- **Fact:** The docker helper answers `cleaned` for a container that is already gone, so a cleanup of a runner that exited before the agent restart settles its placement.
  **Source:** `crates/gridops-host-agent/src/docker.rs:1304-1310`
  **Verbatim excerpt:**
  > ```
  >                 let LocalResourceIdentity::Docker { object_id } = expected_resource else {
  >                     return failed(FailureCode::Unsupported, false);
  >                 };
  >                 match docker(&["inspect", object_id.as_str()]).await {
  >                     Err(error) if missing(&error) => cleaned(expected_resource),
  >                     _ => failed(FailureCode::Runtime, true),
  >                 }
  > ```

- **Fact:** The agent runs a cleanup only on the environment its journal bound to the placement (by placement and generation, not epoch), and only when the command's `expected_resource` is that environment's recorded local identity. So a placement with no confirmed start, whose local identity the server never learned, can't be addressed by any cleanup (design 1, third bullet).
  **Source:** `crates/gridops-host-agent/src/dispatch.rs:233-239` and `crates/gridops-host-agent/src/dispatch.rs:259-273`
  **Verbatim excerpt:**
  > ```
  >         let owned = match placement {
  >             Some((placement_id, generation)) => {
  >                 self.journal
  >                     .placement_environment(placement_id, generation)
  >                     .await?
  >             }
  >             None => None,
  > ```
  > ```
  >             (
  >                 AgentOperation::Inspect { expected_resource }
  >                 | AgentOperation::Drain { expected_resource }
  >                 | AgentOperation::Stop {
  >                     expected_resource, ..
  >                 }
  >                 | AgentOperation::Cleanup { expected_resource },
  >                 Some(_),
  >             ) => match owned {
  >                 Some(environment)
  >                     if environment.local_identity.as_ref() == Some(expected_resource) =>
  >                 {
  >                     environment
  >                 }
  >                 _ => return Ok(refused(FailureCode::Permission)),
  > ```

- **Fact:** The agent journal looks environments up by placement and generation only.
  **Source:** `crates/gridops-host-agent/src/journal.rs:387-399`
  **Verbatim excerpt:**
  > ```
  >     pub async fn placement_environment(
  >         &self,
  >         placement_id: PlacementId,
  >         generation: Generation,
  >     ) -> Result<Option<Environment>> {
  >         sqlx::query("SELECT * FROM environments WHERE placement_id=? AND generation=?")
  > ```

- **Fact:** The agent refuses an envelope whose `host_epoch` is not its session's. So a cleanup of a placement from an earlier epoch must be sealed to the host's current epoch to be run.
  **Source:** `crates/gridops-core/src/fleet/protocol/agent.rs:473-481`
  **Verbatim excerpt:**
  > ```
  >     pub fn validate_binding(&self, session: &ExpectedAgentSession) -> Result<(), CommandError> {
  >         self.check_shape()?;
  >         if self.host_id != session.host_id
  >             || self.host_epoch != session.host_epoch
  >             || self.control_plane_incarnation != session.control_plane_incarnation
  >             || self.authority_session_id != session.authority_session_id
  >         {
  >             return Err(CommandError::Authority);
  >         }
  > ```

- **Fact:** A `host_commands` row's `host_epoch` must equal its placement's `host_epoch` (composite foreign key). So the row of a stale-epoch cleanup keeps the placement's epoch while its envelope carries the host's current one.
  **Source:** `migrations/0022_fleet_foundation.sql:287`
  **Verbatim excerpt:**
  > ```
  >   FOREIGN KEY (placement_id,host_id,backend_id,host_epoch) REFERENCES workload_placements(id,host_id,backend_id,host_epoch),
  > ```

- **Fact:** Delivery (`NEXT_DELIVERY`) selects open commands by host, deadline and sealed session only, not by epoch. So once the undeliverable sweep stops cancelling a stale-epoch cleanup, the poll delivers it unchanged.
  **Source:** `crates/gridops-core/src/fleet/registry/commands.rs:47-53`
  **Verbatim excerpt:**
  > ```
  > pub(super) const NEXT_DELIVERY: &str =
  >     "SELECT c.id,c.payload_json,c.attempt_count FROM host_commands c
  >   WHERE c.host_id=? AND c.state IN ('pending','delivered') AND c.deadline_at>?
  >     AND json_extract(c.payload_json,'$.authority_session_id')=?
  > ```

- **Fact:** `finish` re-issues a cleanup for an uncertain placement only when the start's `RunnerStarted` evidence names its local identity.
  **Source:** `crates/gridops-reconciler/src/fleet.rs:727-730`
  **Verbatim excerpt:**
  > ```
  >     if placement.state == "uncertain"
  >         && let Some(SuccessEvidence::RunnerStarted { local_identity, .. }) =
  >             placement::succeeded_evidence(&app.database, placement.id, "start_runner").await?
  >     {
  > ```

- **Fact:** The webhook's queued-job scale-up sizes each pool by `assigned_queued_jobs`, the ownership rule this change extends. So an ineligible pool sees no owned jobs there, and the webhook needs no ownership rule of its own.
  **Source:** `crates/gridops-api/src/webhooks.rs:909`
  **Verbatim excerpt:**
  > ```
  >         let queued = assigned_queued_jobs(database, &pool_id).await?;
  > ```
