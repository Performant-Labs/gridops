# Evidence: #502, pool setting for the size of the in-memory /tmp

Facts in unchanged code that the change, or T's tests, rely on.

## F (Phase 6)

- **Fact:** The fit rule refuses zero and more than half of the runner's memory.
  **Source:** `crates/gridops-core/src/fleet/protocol/agent.rs:82-84`
  **Verbatim excerpt:**
  > pub const fn in_memory_tmp_fits(tmp_mib: u64, memory_mib: u64) -> bool {
  >     tmp_mib > 0 && tmp_mib <= memory_mib / 2
  > }

- **Fact:** The host agent already takes the size from the command, so no agent change is needed.
  **Source:** `crates/gridops-host-agent/src/docker.rs:476-481`
  **Verbatim excerpt:**
  >         if let Some(mib) = prepared.configuration.in_memory_tmp_mib {
  >             args.extend([
  >                 "--tmpfs".into(),
  >                 format!("/tmp:rw,nosuid,nodev,exec,mode=1777,size={mib}m"),
  >             ]);
  >         }

- **Fact:** The command's own shape check judges any size against the memory in the same command, not against 1024.
  **Source:** `crates/gridops-core/src/fleet/protocol/agent.rs:319-324`
  **Verbatim excerpt:**
  >                     || prepare
  >                         .configuration
  >                         .in_memory_tmp_mib
  >                         .is_some_and(|tmp_mib| {
  >                             !in_memory_tmp_fits(tmp_mib, prepare.resource_request.memory_mib())
  >                         })

- **Fact:** A queued intent is placed only at the profile revision it was made for, so a save that changes the size must move the revision.
  **Source:** `crates/gridops-core/src/fleet/admission.rs:1039`
  **Verbatim excerpt:**
  >             AND p.enabled=1 AND p.revision=i.expected_profile_revision

- **Fact:** The profile's configuration refuses unknown keys, so a size stored in `config_json` would stop the pool on an older API.
  **Source:** `crates/gridops-core/src/fleet/admission.rs:115-117`
  **Verbatim excerpt:**
  > #[derive(Debug, Clone, Default, Deserialize, Serialize)]
  > #[serde(deny_unknown_fields)]
  > struct OperatorConfiguration {

- **Fact:** The web client keeps a refusal's field name in the error's `details`.
  **Source:** `src/features/fleet/contracts.ts:119`
  **Verbatim excerpt:**
  >   z.strictObject({ kind: z.literal("invalid_field"), field: text }),

## T (Phase 7, Verify)

- **Fact:** The web tests submit the settings form by its id.
  **Source:** `src/features/fleet/fleet-profile-section.tsx:25`
  **Verbatim excerpt:**
  > const FORM_ID = "fleet-profile-form";

- **Fact:** The schema tests require every column added to an existing table to be listed, in order, which is why the new column was added to `fleet_schema.rs`.
  **Source:** `crates/gridops-core/tests/fleet_schema.rs:520-522`
  **Verbatim excerpt:**
  > /// Every pre-existing column keeps its definition and position; the only new
  > /// columns on existing tables are the ones listed, appended in order, nullable
  > /// unless a default is given, and every existing row holds the listed value.
