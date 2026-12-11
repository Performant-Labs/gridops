# Evidence: #335 Prefetch new Playwright browser revisions into the browser cache

Source facts in **unchanged** code that the change (F, Phase 6) relies on.

- **Fact:** The only Playwright-cache setter of the remembered runner image is a GitHub Start's `add_playwright_cache`, so `Check::image()` (which reads `PlaywrightCache::image()`) is `None` until a GitHub runner has started with the cache since the agent started.
  **Source:** `crates/gridops-host-agent/src/docker.rs:1091-1095`
  **Verbatim excerpt:**
  > ```
  >         let cache = self.playwright_cache.as_ref()?;
  >         let held = cache.reading().await;
  >         args.extend(cache.start_args(environment));
  >         cache.remember_image(image);
  >         Some(held)
  > ```

- **Fact:** `remove_runner_folder` first tries a plain removal and only falls back to a container of `image` when that fails, so the prefetch folder (written by a container running as the agent's own uid) is removed directly, and a leftover can be removed even with no image known.
  **Source:** `crates/gridops-host-agent/src/docker.rs:990-998`
  **Verbatim excerpt:**
  > ```
  > async fn remove_runner_folder(folder: &Path, image: Option<&str>, cache: &str) {
  >     if remove_tree(folder).await.is_ok() {
  >         return;
  >     }
  >     if let Some(image) = image {
  >         remove_shared_folder(&folder.display().to_string(), image).await;
  >     } else {
  > ```

- **Fact:** `remove_container` (`docker rm -f`) treats a container that is already gone as success, so calling it before each prefetch run, when there is normally no leftover, does not fail the check.
  **Source:** `crates/gridops-host-agent/src/docker.rs:817-831`
  **Verbatim excerpt:**
  > ```
  > /// `docker rm -f name`; a container that is already gone, or already being removed, is no error.
  > async fn remove_container(name: &str) -> anyhow::Result<()> {
  >     match docker(&["rm", "-f", name]).await {
  >         Err(error)
  >             if !missing(&error)
  > ```

- **Fact:** `docker_within` kills only the `docker` client on timeout (`kill_on_drop` on the client process), which is why the prefetch removes its container on any ending other than success. Its error carries the container's stderr, which is how the install's reason (for example `ENOSPC`) reaches the warning.
  **Source:** `crates/gridops-host-agent/src/docker.rs:2545-2565`
  **Verbatim excerpt:**
  > ```
  > async fn docker_within(limit: Duration, args: &[&str]) -> anyhow::Result<String> {
  >     let output = tokio::time::timeout(
  >         limit,
  >         Command::new("docker")
  >             .args(args)
  >             .stdin(Stdio::null())
  >             .kill_on_drop(true)
  >             .output(),
  >     )
  > ```
  > ```
  >     anyhow::ensure!(
  >         output.status.success(),
  >         "`docker {}` failed: {}",
  >         args.first().unwrap_or(&""),
  >         String::from_utf8_lossy(&output.stderr).trim()
  >     );
  >     Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
  > ```

- **Fact:** The harvest refuses, whole, an install that holds a file the agent cannot read, so `make_readable` must run before `harvest` on the prefetch folder.
  **Source:** `crates/gridops-host-agent/src/playwright_cache.rs:401-404`
  **Verbatim excerpt:**
  > ```
  >                 Err(CopyError::Source(_)) => tracing::warn!(
  >                     "Playwright cache: refused to harvest the browser {name} from {}: it holds an absolute link, a link out of it, a file that is not a regular file, or a file the agent cannot read",
  >                     install.display()
  >                 ),
  > ```

- **Fact:** The size limit measures only `store/`, so the new `prefetch/` folder never counts toward it or causes an eviction (as the docs now say).
  **Source:** `crates/gridops-host-agent/src/playwright_cache.rs:502-508`
  **Verbatim excerpt:**
  > ```
  >     /// Over the limit, evicts store entries oldest harvest first (by the manifest's mtime), until
  >     /// under 90% of it (`over-cap`). Only `store/` is measured and evicted from: runners' own
  >     /// folders and staging never count, and nothing outside `playwright-cache/` is ever touched.
  >     pub(crate) async fn enforce_cap(&self, summary: &mut PassSummary) {
  >         let store = self.store();
  >         let mut used = tokio::task::spawn_blocking(move || tree_bytes(&store))
  > ```

- **Fact:** `shared_folder` makes the folder mode 0777 whatever the umask, so a prefetch container running as a user other than the agent (the `nobody` fallback when the agent runs as root) can still write into its folder.
  **Source:** `crates/gridops-host-agent/src/tree.rs:84-96`
  **Verbatim excerpt:**
  > ```
  > pub(crate) fn shared_folder(root: &Path, folder: &Path) -> io::Result<()> {
  > ```
  > ```
  >     platform::set_mode(folder, 0o777)
  > ```
