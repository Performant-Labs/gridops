# Evidence: #394 in-memory /tmp for a pool's runners

- **Fact:** A profile already has a JSON configuration column that is an object and defaults to empty, so no migration is needed.
  **Source:** `migrations/0022_fleet_foundation.sql:164`
  **Verbatim excerpt:**
  >   config_json TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(config_json) AND json_type(config_json) = 'object'),

- **Fact:** A command that fails its shape check while being sealed is an invariant error, not a queue reason, so admission must refuse a cap that doesn't fit before that.
  **Source:** `crates/gridops-core/src/fleet/admission.rs:1336-1338`
  **Verbatim excerpt:**
  >     let envelope = envelope
  >         .seal_hash()
  >         .map_err(|_| FleetError::Invariant("invalid prepare command envelope"))?;

- **Fact:** The agent checks a command's shape, and so the fit rule, before it accepts the command.
  **Source:** `crates/gridops-core/src/fleet/protocol/agent.rs:508-509`
  **Verbatim excerpt:**
  >     pub fn validate_binding(&self, session: &ExpectedAgentSession) -> Result<(), CommandError> {
  >         self.check_shape()?;

- **Fact:** A capability report with a field the server doesn't know is refused, which is why the field needs a protocol version.
  **Source:** `crates/gridops-core/src/fleet/capabilities.rs:110-111`
  **Verbatim excerpt:**
  > #[serde(deny_unknown_fields)]
  > pub struct CapabilityReport {

- **Fact:** The runner container has a hard memory limit, the pool's, which the tmpfs pages count toward.
  **Source:** `crates/gridops-host-agent/src/docker.rs:335-336`
  **Verbatim excerpt:**
  >             "--memory".into(),
  >             format!("{}m", resources.memory_mib()),

- **Fact:** The agent's journal stores the prepared environment with the same strict type, so an older agent can't read one that carries the new field.
  **Source:** `crates/gridops-host-agent/src/journal.rs:455`
  **Verbatim excerpt:**
  >         prepare: from_json(row.get("prepare"))?,

- **Fact:** The runner's own files in `/tmp` are written by its start script after the container starts, so the tmpfs doesn't hide them.
  **Source:** `crates/gridops-core/src/provisioning.rs:318`
  **Verbatim excerpt:**
  > runner_diagnostics=/tmp/gridops-runner-diagnostics.log
