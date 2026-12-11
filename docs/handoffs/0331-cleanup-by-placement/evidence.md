# Evidence: #331 Clean an uncertain placement whose start was never confirmed, by placement

## F (Phase 6)

- **Fact:** a `Succeeded` result of a command stored as `cleanup` releases the placement whenever its evidence is any `Cleaned`, so a `CleanupPlacement` (stored as `cleanup`) settles through the existing path with no change there.
  **Source:** `crates/gridops-core/src/fleet/registry/commands.rs:372-379`
  **Verbatim excerpt:**
  > ```
  >         (CommandOutcome::Succeeded { evidence }, "cleanup") => {
  >             if matches!(evidence.as_ref(), SuccessEvidence::Cleaned { .. }) {
  >                 release(tx, placement_id, now).await?;
  >                 "cleaned"
  >             } else {
  >                 return Ok(());
  >             }
  >         }
  > ```

- **Fact:** `host_commands.kind` accepts `cleanup` and no other cleanup kind, which is why the new variant is stored as `cleanup` and needs no table rebuild.
  **Source:** `migrations/0022_fleet_foundation.sql:303`
  **Verbatim excerpt:**
  > `  kind TEXT NOT NULL CHECK (kind IN ('prepare_environment','start_runner','inspect','drain','stop','cleanup','upgrade_agent','execute_sandbox','sandbox_file','sandbox_artifact')),`

- **Fact:** the host runtime answers the lookup by environment only for Docker and native environments; Tart (and anything else) answers unknown, so a Tart placement with an environment but no bound runner stays uncertain.
  **Source:** `crates/gridops-host-agent/src/runtime.rs:62-74`
  **Verbatim excerpt:**
  > ```
  >     async fn interrupted_start(&self, request: HelperRequest, rebooted: bool) -> StartRemains {
  >         match request
  >             .prepared
  >             .as_ref()
  >             .map(|prepared| prepared.runtime_kind)
  >         {
  >             Some(RuntimeKind::Docker) => self.docker.interrupted_start(request, rebooted).await,
  >             Some(RuntimeKind::NativeProcess) => {
  >                 self.native.interrupted_start(request, rebooted).await
  >             }
  >             _ => StartRemains::Unknown,
  >         }
  >     }
  > ```

- **Fact:** the trait's default lookup answers unknown, and `SocketHelper` (the privileged-helper mode) does not override it, so through the socket the lookup is unknown and nothing is claimed.
  **Source:** `crates/gridops-host-agent/src/helper.rs:102-108` and `crates/gridops-host-agent/src/helper.rs:243-244`
  **Verbatim excerpt:**
  > ```
  >     fn interrupted_start(
  >         &self,
  >         _request: HelperRequest,
  >         _rebooted: bool,
  >     ) -> impl Future<Output = StartRemains> + Send {
  >         async { StartRemains::Unknown }
  >     }
  > ```
  > ```
  >     impl RuntimeHelper for SocketHelper {
  >         async fn call(&self, request: HelperRequest) -> HelperResponse {
  > ```

- **Fact:** the journal stores each received command's full envelope JSON and the boot it was received in, which `Journal::rebooted_since_start` reads (by `$.operation.kind` and `$.operation.prepared_environment_id`) to tell the lookup whether the host rebooted since the environment's start.
  **Source:** `crates/gridops-host-agent/src/journal.rs:249-256`
  **Verbatim excerpt:**
  > ```
  >             "INSERT INTO commands (command_id,request_hash,envelope,received_at,boot_id)
  >              VALUES (?,?,?,?,?) ON CONFLICT(command_id) DO NOTHING",
  >         )
  >         .bind(&command_id)
  >         .bind(&envelope.request_hash)
  >         .bind(to_json(envelope)?)
  >         .bind(gridops_core::now_millis())
  >         .bind(crate::probe::boot_id())
  > ```

- **Fact:** `AgentOperation` is internally tagged by `kind`, so a `StartRunner` envelope's operation is stored flat as `{"kind":"start_runner","prepared_environment_id":…}`, the JSON paths `rebooted_since_start` queries.
  **Source:** `crates/gridops-core/src/fleet/protocol/agent.rs:161-165`
  **Verbatim excerpt:**
  > ```
  > #[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
  > #[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
  > pub enum AgentOperation {
  >     PrepareEnvironment(PrepareEnvironment),
  >     StartRunner(StartRunner),
  > ```
