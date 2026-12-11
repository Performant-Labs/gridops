# Evidence: #339 retry the registration-material fetch

## F (Phase 6)

- **Fact:** Docker's start removes the runner-tools and Playwright folders Prepare staged whenever the start does not succeed, including a start refused for missing material. That is why the dispatcher still calls the runtime for a start whose material never came, and only then replaces its answer with `control_plane`.
  **Source:** `crates/gridops-host-agent/src/docker.rs:184-191`
  **Verbatim excerpt:**
  > ```
  >     async fn start(&self, request: &HelperRequest) -> HelperResponse {
  >         let response = self.start_runner(request).await;
  >         if !matches!(response, HelperResponse::Succeeded { .. }) {
  >             self.remove_runner_tools_after_failed_start(request).await;
  >             self.remove_playwright_folder_after_failed_start(request)
  >                 .await;
  >         }
  >         response
  > ```

- **Fact:** A Docker start with no material is refused before any container exists, as `Configuration, false`. This is the answer the dispatcher replaces, and the one a 4xx-refused fetch still gets.
  **Source:** `crates/gridops-host-agent/src/docker.rs:203-207`
  **Verbatim excerpt:**
  > ```
  >             request.bootstrap.as_ref(),
  >             &request.operation,
  >         )
  >         else {
  >             return failed(FailureCode::Configuration, false);
  > ```

- **Fact:** The helper-socket runtime does not forward `discard_environment`: its `RuntimeHelper` impl defines only `call` and `backends`, so the trait's no-op default applies. Cleanup through `discard_environment` would leave the folders behind on a machine that uses the socket. Calling the runtime's `call` does not.
  **Source:** `crates/gridops-host-agent/src/helper.rs:258-259`, `crates/gridops-host-agent/src/helper.rs:273`
  **Verbatim excerpt:**
  > ```
  >     impl RuntimeHelper for SocketHelper {
  >         async fn call(&self, request: HelperRequest) -> HelperResponse {
  > ```
  > ```
  >         async fn backends(&self) -> Vec<ObservedBackend> {
  > ```

- **Fact:** Claiming a bootstrap reference doesn't erase it (it only stamps `claimed_at` once). A fetch that reached the server but whose answer was lost can therefore be fetched again.
  **Source:** `crates/gridops-core/src/fleet/registry/commands.rs:201-203`
  **Verbatim excerpt:**
  > ```
  >         sqlx::query(
  >             "UPDATE fleet_bootstrap_material SET claimed_at=COALESCE(claimed_at,?) WHERE reference=?",
  >         )
  > ```

- **Fact:** The supervisor takes `now`, which the dispatcher checks against the deadline, after the fetch. So a start whose fetches end with time left is answered in time, and a fetch that outlasts the deadline is still answered `deadline`, as today.
  **Source:** `crates/gridops-host-agent/src/supervisor.rs:501`, `crates/gridops-host-agent/src/dispatch.rs:131-137`
  **Verbatim excerpt:**
  > ```
  >                 let (session, now) = (session.clone(), now()?);
  > ```
  > ```
  >             Receipt::New if !in_time => {
  >                 tracing::warn!(
  >                     command,
  >                     placement,
  >                     "a command arrived after its deadline; answered as not run"
  >                 );
  >                 refused(FailureCode::Deadline)
  > ```

- **Fact:** Each agent request times out after 30 s (10 s to connect). With a 30 s start deadline, a fetch that hangs to its timeout can't be retried and ends past the deadline.
  **Source:** `crates/gridops-host-agent/src/client.rs:81-82`
  **Verbatim excerpt:**
  > ```
  >             .connect_timeout(Duration::from_secs(10))
  >             .timeout(Duration::from_secs(30))
  > ```

- **Fact:** The server records the agent's `retryable` flag, and nothing else reads it. Whether a failed start is retried and whether it counts toward the gate depend only on `reason` and `agent_code` (`retry.rs` and `start_health.rs`, both in the diff).
  **Source:** `crates/gridops-core/src/fleet/registry/commands.rs:465-468`
  **Verbatim excerpt:**
  > ```
  >             let failure = PlacementFailure::new(PlacementFailureReason::AgentReported, message)
  >                 .with("command_kind", kind)
  >                 .with("agent_code", agent_code)
  >                 .with("retryable", *retryable);
  > ```
