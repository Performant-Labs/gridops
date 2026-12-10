# Evidence: #299 verified runner cache

Facts in code this change does not modify that the change (or T's tests) relies on. Entries from F (Phase 6).

- **Fact:** Cleanup removes a runner's per-runner tool folder through the existing `remove_shared_folder`: an empty folder is removed directly. Otherwise a throwaway container from the runner's image empties it (the files a root job wrote are not the agent's to delete), and then the folder is removed.
  **Source:** `crates/gridops-host-agent/src/docker.rs:1252-1282`
  **Verbatim excerpt:**
  > async fn remove_shared_folder(folder: &str, image: &str) {
  >     if std::fs::remove_dir(folder).is_ok() {
  >         return;
  >     }
  >     let mount = format!("{folder}:/w");
  >     let emptied = docker(&[
  >         "run",
  >         "--rm",
  >         "--pull=never",
  > ...
  >         "find /w -mindepth 1 -delete",
  >     ])
  >     .await
  >     .is_ok();
  >     if !emptied || std::fs::remove_dir(folder).is_err() {
  >         tracing::warn!("Could not remove the runner folder {folder}");
  >     }
  > }

- **Fact:** the archive builder reuses #297's `git()` helper. Its child process drops every inherited `GIT_*` variable, ignores the system and global configuration (so no credential helper is configured), and never prompts, so an anonymous fetch of a private action fails instead of waiting.
  **Source:** `crates/gridops-host-agent/src/git_cache/store.rs:381-392`
  **Verbatim excerpt:**
  > fn command(config: &[(&str, String)]) -> Command {
  >     let mut command = Command::new("git");
  >     for (name, _) in std::env::vars_os() {
  >         if name.to_string_lossy().starts_with("GIT_") {
  >             command.env_remove(name);
  >         }
  >     }
  >     command
  >         .env("GIT_CONFIG_NOSYSTEM", "1")
  >         .env("GIT_CONFIG_GLOBAL", "/dev/null")
  >         .env("GIT_TERMINAL_PROMPT", "0")
  >         .env("GIT_CONFIG_COUNT", config.len().to_string());

- **Fact:** `ActionRef::checked` validates the worker log's owner and repository with #297's validator, `mirror_path`. It returns `None` unless the owner is ASCII alphanumerics, `-` and `_`, and the repository is those plus `.` (never `.` itself and never containing `..`). `valid` also rejects empty names, names over 100 characters and names starting with `-`.
  **Source:** `crates/gridops-host-agent/src/git_cache/store.rs:39-55`
  **Verbatim excerpt:**
  > pub fn mirror_path(root: &Path, owner: &str, repo: &str) -> Option<PathBuf> {
  >     let owner_ok = valid(owner, |c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
  >     let repo_ok = valid(repo, |c| {
  >         c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.'
  >     }) && repo != "."
  >         && !repo.contains("..");
  > ...
  > fn valid(name: &str, allowed: impl Fn(char) -> bool) -> bool {
  >     !name.is_empty() && name.len() <= 100 && !name.starts_with('-') && name.chars().all(allowed)
  > }

- **Fact:** a Start's `shared` flag, which selects `runner_args(environment, true)` (archives only) and the rename into `<work folder>/_tool`, is the existing externals-cache condition: a GitHub runner whose request shares the Docker socket.
  **Source:** `crates/gridops-host-agent/src/docker.rs:1322-1324`
  **Verbatim excerpt:**
  > fn uses_externals_cache(request: &HelperRequest, prepared: &PrepareEnvironment) -> bool {
  >     request.docker_socket && !prepared.target.is_gitlab()
  > }

- **Fact:** a runner sharing the socket already gets its tool cache at `<work folder>/_tool` through its own `RUNNER_TOOL_CACHE`/`AGENT_TOOLSDIRECTORY`, so the runner cache adds no second pair of tool variables for it.
  **Source:** `crates/gridops-host-agent/src/docker.rs:1372-1391`
  **Verbatim excerpt:**
  >     let tools = format!("{work}/_tool");
  > ...
  >         format!("RUNNER_TOOL_CACHE={tools}"),
  >         "-e".into(),
  >         format!("AGENT_TOOLSDIRECTORY={tools}"),

- **Fact:** the work folder that Start renames the prepared tool folder into is `/var/lib/gridops-agent/work/<environment>`. Under the systemd unit, the state directory (which holds `runner-cache/tools/runners/<environment>`) is `/var/lib/gridops-agent` too. So the rename is within one file system, as the brief assumes; `EXDEV` is still handled.
  **Source:** `crates/gridops-core/src/fleet/work_folder.rs:34,50-52`; `deploy/systemd/gridops-host-agent.service:12,22`
  **Verbatim excerpt:**
  > pub const SHARED_WORK_ROOT: &str = "/var/lib/gridops-agent/work";
  > ...
  > pub fn shared_work_folder(environment: impl Display) -> String {
  >     format!("{SHARED_WORK_ROOT}/{environment}")
  > }

  > Environment=GRIDOPS_AGENT_STATE_DIR=/var/lib/gridops-agent
  > ...
  > StateDirectory=gridops-agent

- **Fact:** (F, S-rework round) Start passes `start_args` a work folder exactly when the runner shares the Docker socket. So `work.is_some()` in `start_args`, which now picks the mounts through the same `mounts(shared)` decision as `runner_args`, is the `shared` flag.
  **Source:** `crates/gridops-host-agent/src/docker.rs:583-585`
  **Verbatim excerpt:**
  >         let work =
  >             shared.then(|| PathBuf::from(gridops_core::fleet::shared_work_folder(environment)));
  >         args.extend(cache.start_args(environment, work.as_deref()));

- **Fact:** (F, S-rework round) Cleanup awaits `record_worker_logs` before it harvests and then removes the runner's folders. The bound on the worker-log read therefore also bounds how long a hostile log can delay that removal.
  **Source:** `crates/gridops-host-agent/src/docker.rs:657-666`
  **Verbatim excerpt:**
  >     async fn finish(self) {
  >         if let Some(diag) = &self.diag {
  >             if let Err(error) = self.cache.record_worker_logs(diag).await {
  >                 tracing::warn!(
  >                     "Runner cache: could not read the worker log in {}: {error:#}",
  >                     diag.display()
  >                 );
  >             }
  >         }
  >         if let Some(tool_cache) = &self.tool_cache {
