# Evidence: #300 integrity pass for the package cache

Source facts in unchanged code that the change or T's tests rely on.

## F (Phase 6)

- **Fact:** a GitHub Start reaches the package-cache lock only through `PackageCache::starting()`, so the Start signal F added inside `starting()` fires on every cached Start, and `add_package_cache` itself does not change.
  **Source:** `crates/gridops-host-agent/src/docker.rs:447`
  **Verbatim excerpt:**
  > `        let held = cache.starting().await;`

- **Fact:** `docker()` kills the `docker` client when its future is dropped or after 10 minutes, but that does not stop the container, so the pass runs `docker rm -f` on every way the npm verify wait ends other than the container ending by itself. Its error carries the subcommand and npm's stderr, not the exit code, so the warn line logs `{error:#}`.
  **Source:** `crates/gridops-host-agent/src/docker.rs:1762-1784`
  **Verbatim excerpt:**
  > ```
  > async fn docker(args: &[&str]) -> anyhow::Result<String> {
  >     let output = tokio::time::timeout(
  >         Duration::from_mins(10),
  >         Command::new("docker")
  >             .args(args)
  >             .stdin(Stdio::null())
  >             .kill_on_drop(true)
  >             .output(),
  >     )
  >     .await?
  > ```
  > ```
  >     anyhow::ensure!(
  >         output.status.success(),
  >         "`docker {}` failed: {}",
  >         args.first().unwrap_or(&""),
  >         String::from_utf8_lossy(&output.stderr).trim()
  >     );
  > ```

- **Fact:** a `docker rm -f` on a container that is already gone is recognised by `missing()`, which `remove_container` treats as done.
  **Source:** `crates/gridops-host-agent/src/docker.rs:1787-1790`
  **Verbatim excerpt:**
  > ```
  > fn missing(error: &anyhow::Error) -> bool {
  >     let message = error.to_string().to_ascii_lowercase();
  >     message.contains("no such object") || message.contains("no such container")
  > }
  > ```

- **Fact:** `used_bytes`, which `cargo.rs` reuses for an evicted source folder's bytes, does not follow a link below the folder it is given. It does read that folder itself, so `cargo.rs` calls it only after `symlink_metadata` has shown the folder is a real folder, never a link.
  **Source:** `crates/gridops-host-agent/src/package_cache.rs:249-265`
  **Verbatim excerpt:**
  > ```
  > fn used_bytes(root: &Path) -> u64 {
  >     let mut total = 0_u64;
  >     let mut pending = vec![root.to_path_buf()];
  >     while let Some(folder) = pending.pop() {
  >         let Ok(entries) = fs::read_dir(&folder) else {
  >             continue;
  >         };
  >         for entry in entries.flatten() {
  >             // `DirEntry::metadata` does not follow a symlink.
  >             let Ok(metadata) = entry.metadata() else {
  >                 continue;
  >             };
  >             if metadata.is_dir() {
  >                 pending.push(entry.path());
  >             } else if metadata.is_file() {
  >                 total = total.saturating_add(metadata.len());
  >             }
  > ```
