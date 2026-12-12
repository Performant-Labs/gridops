# Evidence: #365 (unchanged code the change relies on)

## F (Phase 6)

- **Fact:** `shared_folder` creates one folder and sets it to mode 0777 whatever the umask; re-running it on an existing folder only re-applies the mode. `make_mount_points` relies on this for `<root>/`, `<tool>/` and `<tool>/<version>/`.
  **Source:** `crates/gridops-host-agent/src/tree.rs:84-97`
  **Verbatim excerpt:**
  > pub(crate) fn shared_folder(root: &Path, folder: &Path) -> io::Result<()> {
  >     fs::create_dir_all(root)?;
  >     match fs::create_dir(folder) {
  >         Err(error) if error.kind() != io::ErrorKind::AlreadyExists => return Err(error),
  >         _ => {}
  >     }
  >     if !is_real_dir(folder) {
  >         return Err(io::Error::other(format!(
  >             "{} is not a folder",
  >             folder.display()
  >         )));
  >     }
  >     platform::set_mode(folder, 0o777)
  > }

- **Fact:** harvest stages the job's files at `<staging>/entry` and the manifest of exactly those files at `<staging>/manifest`. `stage_unit` then wraps `entry` into the unit folder, so the manifest still lists `<arch>/`'s contents.
  **Source:** `crates/gridops-host-agent/src/verified_tree.rs:247-256`
  **Verbatim excerpt:**
  > pub(crate) fn stage_harvest(source: &Path, staging: &Path, skip: &[&str]) -> Result<(), CopyError> {
  >     let entry = staging.join("entry");
  >     let listing = copy_tree(source, Some(&entry), skip)?;
  >     match link_out_of(&entry) {
  >         Ok(None) => {}
  >         Ok(Some(_)) => return Err(CopyError::Source(Reason::HashMismatch)),
  >         Err(error) => return Err(CopyError::Target(error)),
  >     }
  >     fs::write(staging.join("manifest"), manifest_text(&listing)).map_err(CopyError::Target)
  > }

- **Fact:** `place_harvest` (shared with Playwright, unchanged) refuses when the target or its manifest exists, and renames the entry before its manifest.
  **Source:** `crates/gridops-host-agent/src/verified_tree.rs:260-270`
  **Verbatim excerpt:**
  > pub(crate) fn place_harvest(staging: &Path, target: &Path, manifest: &Path) -> io::Result<bool> {
  >     if fs::symlink_metadata(target).is_ok() || fs::symlink_metadata(manifest).is_ok() {
  >         return Ok(false);
  >     }
  >     if let Some(parent) = target.parent() {
  >         fs::create_dir_all(parent)?;
  >     }
  >     fs::rename(staging.join("entry"), target)?;
  >     fs::rename(staging.join("manifest"), manifest)?;
  >     Ok(true)
  > }

- **Fact:** manifest lines use paths relative to the hashed folder, so a manifest written for the old `<version>/<arch>/` verifies unchanged against `<arch>.unit/<arch>/`. This is why the conversion only renames the manifest.
  **Source:** `crates/gridops-host-agent/src/verified_tree.rs:132-136`
  **Verbatim excerpt:**
  > let path = if relative.is_empty() {
  >     name.to_owned()
  > } else {
  >     format!("{relative}/{name}")
  > };

- **Fact:** the pass's orphan sweep deletes `X.sha256` only when `X` is missing. `<arch>.unit.sha256` strips to `<arch>.unit`, which exists, so a unit's manifest survives a full pass (A finding 10).
  **Source:** `crates/gridops-host-agent/src/runner_cache/mod.rs:1133-1139`
  **Verbatim excerpt:**
  > for file in children(&version) {
  >     let orphan = file_name(&file)
  >         .and_then(|name| name.strip_suffix(".sha256").map(str::to_owned))
  >         .is_some_and(|arch| fs::symlink_metadata(version.join(arch)).is_err());
  >     if orphan {
  >         let _ = fs::remove_file(&file);
  >     }

- **Fact:** Cleanup takes as the tool cache only a mount source that is a direct child of the shared work root (then `<it>/_tool`) or of `tools/runners`. A unit source, `runner-cache/tools/store/<tool>/<version>/<arch>.unit`, is neither, so Cleanup never harvests from, makes readable or removes a store unit (A finding 7).
  **Source:** `crates/gridops-host-agent/src/runner_cache/mod.rs:224-235`
  **Verbatim excerpt:**
  > let child_of = |root: &Path| {
  >     mounts
  >         .iter()
  >         .map(|mount| Path::new(mount.trim()))
  >         .find(|mount| is_direct_child(mount, root))
  >         .map(Path::to_path_buf)
  > };
  > let tools_root = runner_tools_root(runner_cache_root);
  > CleanupSources {
  >     tool_cache: child_of(work_root)
  >         .map(|work| work.join("_tool"))
  >         .or_else(|| child_of(&tools_root)),

- **Fact:** a socket-sharing runner's tool-cache variables already point at `<work>/_tool`, and its work folder is mounted at the same path. That is why the unit mounts' targets are `<work>/_tool/<tool>/<version>` and the runner cache adds no variables for it.
  **Source:** `crates/gridops-host-agent/src/docker.rs:2102-2121`
  **Verbatim excerpt:**
  > let tools = format!("{work}/_tool");
  > vec![
  >     "-v".into(),
  >     format!("{socket}:/var/run/docker.sock"),
  >     "-v".into(),
  >     format!("{work}:{work}"),
  > ...
  >     "-e".into(),
  >     format!("RUNNER_TOOL_CACHE={tools}"),
  >     "-e".into(),
  >     format!("AGENT_TOOLSDIRECTORY={tools}"),

- **Fact:** `shared_runner` creates the work folder before Start reaches the runner cache, so `make_mount_points` makes `<work>/_tool` inside a folder that already exists.
  **Source:** `crates/gridops-host-agent/src/docker.rs:2230`
  **Verbatim excerpt:**
  > create_shared_folder(&paths.work_root, &paths.work).map_err(|error| {

- **Fact:** the hourly pass's mount match (reused unchanged for the runner cache) matches a whole source between `,` separators of `docker ps -a --no-trunc --format {{.Mounts}}`.
  **Source:** `crates/gridops-host-agent/src/docker.rs:1236-1243`
  **Verbatim excerpt:**
  > Ok(sources
  >     .iter()
  >     .filter(|source| {
  >         let wanted = format!(",{},", source.display());
  >         lines.iter().any(|line| line.contains(&wanted))
  >     })
  >     .map(|source| source.to_path_buf())
  >     .collect())

- **Fact:** the wire spelling of the architecture is snake_case of `X64` / `Arm64`, so `x64` / `arm64`, the same as Node's `os.arch()`. `probe::architecture_name` returns exactly these.
  **Source:** `crates/gridops-core/src/fleet/domain.rs:280-285`
  **Verbatim excerpt:**
  > #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
  > #[serde(rename_all = "snake_case")]
  > pub enum Architecture {
  >     X64,
  >     Arm64,
  > }

## T (Phase 7, GREEN)

- **Fact:** a tool unit expires 30 days after its manifest's mtime, so the tests that set a manifest's mtime to 31 days ago expect an `expired` eviction (`the_pass_evicts_damaged_unrecorded_unused_and_expired_entries`, `an_evicted_unit_stays_readable_until_no_container_mounts_it`).
  **Source:** `crates/gridops-host-agent/src/runner_cache/mod.rs:83-85` (the rule is applied at `:1063-1064` of the same file as `modified(&entry.manifest)` older than `TOOL_EXPIRES_AFTER`)
  **Verbatim excerpt:**
  > const UNUSED_AFTER: Duration = Duration::from_hours(14 * 24);
  > /// A tool-store entry is evicted this long after it was harvested.
  > const TOOL_EXPIRES_AFTER: Duration = Duration::from_hours(30 * 24);

- **Fact:** a runner's own folder with no container is orphaned after one hour, and a staging folder is stale after two, which is why tests that age folders use hours (not minutes) when they need the agent to treat something as old.
  **Source:** `crates/gridops-host-agent/src/verified_tree.rs:30-33`
  **Verbatim excerpt:**
  > /// A runner's own folder with no container is removed once it is this old.
  > pub(crate) const ORPHAN_AFTER: Duration = Duration::from_hours(1);
  > /// Staging older than this is left by a crash, not by work in progress.
  > pub(crate) const STAGING_STALE_AFTER: Duration = Duration::from_hours(2);
