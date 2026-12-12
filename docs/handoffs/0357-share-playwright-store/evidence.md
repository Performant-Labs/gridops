# Evidence: #357 share the Playwright store read-only

Facts in unchanged code that the change or T's tests rely on.

- **Fact:** `feed_secret` closes the `docker start --interactive` child's stdin and kills that child immediately afterwards, so a stand-in `docker start` that does work after reading stdin to EOF is killed before it does it (the cause of the one remaining RED, see handoff-F "Tests that look wrong").
  **Source:** `crates/gridops-host-agent/src/docker.rs:1728-1730`
  **Verbatim excerpt:**
  > ```
  >     tokio::time::sleep(Duration::from_millis(500)).await;
  >     drop(stdin);
  >     let _ = child.start_kill();
  > ```
- **Fact:** Docker's bind mounts are set up by the `docker start` that `feed_secret` runs, after `docker create`; this is why Start now holds the Playwright guard until `feed_secret` returns.
  **Source:** `crates/gridops-host-agent/src/docker.rs:1704-1706`
  **Verbatim excerpt:**
  > ```
  > async fn feed_secret(id: &str, secret: &str) -> anyhow::Result<()> {
  >     let mut child = Command::new("docker")
  >         .args(["start", "--interactive", id])
  > ```
- **Fact:** Staging folders are deleted by mtime after 2 hours, whatever is mounted, so an evicted entry is not parked there (the eviction test ages entries to 3 h to catch that).
  **Source:** `crates/gridops-host-agent/src/verified_tree.rs:32, 341-346`
  **Verbatim excerpt:**
  > ```
  > pub(crate) const STAGING_STALE_AFTER: Duration = Duration::from_hours(2);
  > ...
  > pub(crate) async fn remove_stale_staging(staging: &Path, now: SystemTime) {
  >     for folder in children(staging) {
  >         if modified(&folder).is_ok_and(|made| older_than(now, made, STAGING_STALE_AFTER)) {
  >             let _ = remove_tree(&folder).await;
  > ```
- **Fact:** A runner folder with no container of the agent is moved aside (into `removing/`, then deleted) once older than one hour, so `removing/` is no place for a mounted entry either.
  **Source:** `crates/gridops-host-agent/src/verified_tree.rs:30, 324-326`
  **Verbatim excerpt:**
  > ```
  > pub(crate) const ORPHAN_AFTER: Duration = Duration::from_hours(1);
  > ...
  >         let stale = is_real_dir(&folder)
  >             && !owned.contains(&name)
  >             && modified(&folder).is_ok_and(|made| older_than(now, made, ORPHAN_AFTER));
  > ```
- **Fact:** Harvest takes only folders with Playwright's `INSTALLATION_COMPLETE` as a regular file, so Docker's empty mount points in a runner's folder are never harvested.
  **Source:** `crates/gridops-host-agent/src/playwright_cache.rs:629-631`
  **Verbatim excerpt:**
  > ```
  >             let complete = is_real_dir(&install)
  >                 && fs::symlink_metadata(install.join(COMPLETE))
  >                     .is_ok_and(|metadata| metadata.is_file());
  > ```
- **Fact:** Harvest skips a name the store already has, so a mounted store entry is never replaced through a runner's folder.
  **Source:** `crates/gridops-host-agent/src/playwright_cache.rs:332`
  **Verbatim excerpt:**
  > ```
  >             if fs::symlink_metadata(&target).is_ok() || fs::symlink_metadata(&manifest).is_ok() {
  > ```
- **Fact:** Cleanup picks the runner's own Playwright folder as the mount source that is a direct child of `runners/`; `store/<name>` is not, so Cleanup never makes readable, harvests from or removes a store entry.
  **Source:** `crates/gridops-host-agent/src/playwright_cache.rs:311`
  **Verbatim excerpt:**
  > ```
  >             .find(|mount| is_direct_child(mount, &root))
  > ```
- **Fact:** Cleanup's leftover-folder removal also takes only direct children of the per-runner roots, so the new `store/<name>` mount sources are never removed.
  **Source:** `crates/gridops-host-agent/src/docker.rs:1900-1902`
  **Verbatim excerpt:**
  > ```
  >             }) || runner_roots
  >                 .iter()
  >                 .any(|root| is_direct_child(Path::new(line), root))
  > ```
