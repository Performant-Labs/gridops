# Evidence: #483

- **Fact:** The manager's limit for a read from the agent, which the new field names, is 5 seconds.
  **Source:** `crates/gridops-manager/src/main.rs:904`
  **Verbatim excerpt:**
  > const TART_AGENT_READ_TIMEOUT: Duration = Duration::from_secs(5);

- **Fact:** An admission's health read goes through `tart_agent_read`, which passes that limit to `tart_agent_call`.
  **Source:** `crates/gridops-manager/src/main.rs:967-976`
  **Verbatim excerpt:**
  > async fn tart_agent_read(agent: &TartAgent, path: &str) -> Result<Value, ManagerError> {
  >     tart_agent_call(
  >         agent,
  >         reqwest::Method::GET,
  >         path,
  >         None,
  >         Some(TART_AGENT_READ_TIMEOUT),
  >     )
  >     .await
  > }

- **Fact:** A start or removal passes no limit, so it never gives `timeLimitSeconds`.
  **Source:** `crates/gridops-manager/src/main.rs:986`
  **Verbatim excerpt:**
  >     tart_agent_call(agent, method, path, body, None).await

- **Fact:** `tart_agent_unavailable` is a deferred error, so the pool waits and its reason is the error's text.
  **Source:** `crates/gridops-reconciler/src/main.rs:5645`
  **Verbatim excerpt:**
  >         "[tart_agent_unavailable]",

- **Fact:** The waiting event is written only when the pool was not waiting yet.
  **Source:** `crates/gridops-reconciler/src/main.rs:5785`
  **Verbatim excerpt:**
  >     if pool.state != "waiting" {

- **Fact:** The Tart installer writes the whole plist from the template on every run, then unloads and loads the agent.
  **Source:** `scripts/install-tart-agent.sh:275-281`
  **Verbatim excerpt:**
  >   "${plist_source}" > "${plist_target}"
  > chmod 600 "${plist_target}"
  > plutil -lint "${plist_target}" >/dev/null
  > 
  > launchctl bootout "gui/${UID}/dev.gridops.tart-agent" 2>/dev/null || true
  > launchctl bootstrap "gui/${UID}" "${plist_target}"
  > launchctl kickstart -k "gui/${UID}/dev.gridops.tart-agent"

- **Fact:** The installer that installs the same host agent uses `Interactive`.
  **Source:** `scripts/install.sh:198`
  **Verbatim excerpt:**
  >   <key>ProcessType</key><string>Interactive</string>

- **Fact:** The pool page still calls any wait that is not for a VM slot a wait for host capacity (not changed here).
  **Source:** `src/features/runner-pools/waiting-notice.ts:20`
  **Verbatim excerpt:**
  >   return { title: "Waiting for host capacity", body: reason ? `${reason} ${generic}` : generic };
