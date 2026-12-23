# Evidence: #414 a job's work folder in memory

- **Fact:** The server names every runner `<pool name>-<8 lowercase hex>` (the same line is in `crates/gridops-api/src/resources.rs`, and `crates/gridops-core/src/fleet/retry.rs` does the same for a retry).
  **Source:** `crates/gridops-reconciler/src/main.rs:2607-2608`
  **Verbatim excerpt:**
  >     let suffix = uuid::Uuid::new_v4().simple().to_string()[..8].to_owned();
  >     let runner_name = format!("{}-{suffix}", pool.name);

- **Fact:** Pool names are lowercase letters, digits and `-`, not at either end, so neither `=` nor `,` can be in one; the length, 2 to 48, is checked by the caller.
  **Source:** `crates/gridops-core/src/models.rs:676-682`
  **Verbatim excerpt:**
  > fn valid_pool_name(value: &str) -> bool {
  >     !value.starts_with('-')
  >         && !value.ends_with('-')
  >         && value
  >             .bytes()
  >             .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
  > }

- **Fact:** The I/O probe looks up the device of the work root itself, never of a child, so the links in it do not matter to it.
  **Source:** `crates/gridops-host-agent/src/probe.rs:562-563`
  **Verbatim excerpt:**
  >     for path in [DOCKER_DATA_ROOT, gridops_core::fleet::SHARED_WORK_ROOT] {
  >         if let Some(disk) = backing_disk(std::path::Path::new(path)) {

- **Fact:** The harvest's walk takes only real folders and regular marker files, so a link copied out of the volume is never followed.
  **Source:** `crates/gridops-host-agent/src/runner_cache/mod.rs:1642-1645`
  **Verbatim excerpt:**
  >                 let marked = fs::symlink_metadata(&marker).is_ok_and(|metadata| metadata.is_file());
  >                 if let (true, true, Some(tool_name), Some(version_name)) = (
  >                     marked,
  >                     is_real_dir(&entry),

- **Fact:** The harvest refuses an entry that holds an absolute link.
  **Source:** `crates/gridops-host-agent/src/verified_tree.rs:143-145`
  **Verbatim excerpt:**
  >                 if link.is_absolute() {
  >                     return Err(CopyError::Source(Reason::HashMismatch));
  >                 }

- **Fact:** The Go read takes only real folders whose names do not start with `_`.
  **Source:** `crates/gridops-host-agent/src/runner_cache/go.rs:217`
  **Verbatim excerpt:**
  >             is_real_dir(repo) && file_name(repo).is_some_and(|name| !name.starts_with('_'))

- **Fact:** The sweep's list of runners that still have a container covers every state and goes by the runner label, which the holder does not carry.
  **Source:** `crates/gridops-host-agent/src/docker.rs:1297-1306`
  **Verbatim excerpt:**
  > async fn owned_environments() -> anyhow::Result<std::collections::HashSet<String>> {
  >     let listing = docker(&[
  >         "ps",
  >         "-a",
  >         "--no-trunc",
  >         "--filter",
  >         &format!("label={LABEL}"),
  >         "--format",
  >         &format!("{{{{.Label \"{LABEL}\"}}}}"),
  >     ])

- **Fact:** A Start cut short by an agent restart whose container exists is bound to it, so its Cleanup still comes and removes the folder in memory.
  **Source:** `crates/gridops-host-agent/src/dispatch.rs:226-231`
  **Verbatim excerpt:**
  >                     match self.helper.interrupted_start(request, rebooted).await {
  >                         StartRemains::Runner(identity) => {
  >                             self.journal
  >                                 .bind_local_identity(environment.id, &identity)
  >                                 .await?;
  >                             identity

- **Fact:** A cleanup by placement, for a Start that bound no runner, asks the runtime through `interrupted_start` with the placement operation (the recovery of a cut-short Start asks the same method).
  **Source:** `crates/gridops-host-agent/src/dispatch.rs:400-402`
  **Verbatim excerpt:**
  >             let rebooted = self.journal.rebooted_since_start(environment.id).await?;
  >             let request = self.request(Some(&environment), &envelope.operation, None);
  >             match self.helper.interrupted_start(request, rebooted).await {

- **Fact:** The test's copy of today's `docker create` arguments takes memory from the runner's limit and sets no swap option.
  **Source:** `crates/gridops-host-agent/src/docker.rs:425-428`
  **Verbatim excerpt:**
  >             "--memory".into(),
  >             format!("{}m", resources.memory_mib()),
  >             "--pids-limit".into(),
  >             "4096".into(),

- **Fact:** A Start of a GitHub runner whose container already exists answers with that container before anything of the folder in memory is made or removed.
  **Source:** `crates/gridops-host-agent/src/docker.rs:240-244`
  **Verbatim excerpt:**
  >         let name = format!("gridops-{environment}");
  >         // A retried start finds the container it already created.
  >         if let Ok(id) = docker(&["inspect", "-f", "{{.Id}}", &name]).await {
  >             return started(start, id);
  >         }

- **Fact:** The agent binary takes no other shared work root than this one, which is why its test (`the_agent_reads_...`) must not run beside a host agent's folder.
  **Source:** `crates/gridops-core/src/fleet/work_folder.rs:34`
  **Verbatim excerpt:**
  > pub const SHARED_WORK_ROOT: &str = "/var/lib/gridops-agent/work";
