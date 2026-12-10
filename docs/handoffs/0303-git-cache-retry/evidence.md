# Evidence: #303 (unchanged source the change relies on)

- **Fact:** the Docker runtime gives a runner the cache's `GIT_CONFIG_*` arguments only while `Handle::is_up()` is true, so a runner created while the bind is still being retried gets no cache settings.
  **Source:** `crates/gridops-host-agent/src/docker.rs:220-222`
  **Verbatim excerpt:**
  > // Only while the listener is up: git does not fall back when its proxy is unreachable.
  > if let Some(cache) = self.git_cache.as_ref().filter(|cache| cache.is_up()) {
  >     args.extend(cache.runner_args());

- **Fact:** `main.rs` logs any `Err` from `git_cache::start` at error level and runs without the cache, so the unspecified-address refusal (whose message names `GRIDOPS_AGENT_GIT_CACHE_LISTEN`) reaches the agent log with no `main.rs` code change.
  **Source:** `crates/gridops-host-agent/src/main.rs:364-370`
  **Verbatim excerpt:**
  > match git_cache::start(git_cache::Config::new(root, listen).with_max_bytes(max_bytes)).await {
  >     Ok(cache) => Some(cache),
  >     Err(error) => {
  >         tracing::error!("running without the Git cache: {error:#}");
  >         None
  >     }

- **Fact:** `Store::locks` returns the one shared `Locks` per mirror for the life of the agent, so maintenance's bounded `write_owned()` waits on the same `access` lock that serving holds shared.
  **Source:** `crates/gridops-host-agent/src/git_cache/store.rs:117-130`
  **Verbatim excerpt:**
  > /// The locks of the mirror at `path`; one set per mirror for the life of
  > /// the agent, so that every holder shares them.
  > pub(super) fn locks(&self, path: &Path) -> Arc<Locks> {
  >     Arc::clone(
  >         lock(&self.locks)
  >             .entry(path.to_path_buf())

- **Fact:** serving holds a mirror's `access` lock shared through an owned read guard, which a runner that stops reading keeps held.
  **Source:** `crates/gridops-host-agent/src/git_cache/store.rs:143-145`
  **Verbatim excerpt:**
  > let locks = self.locks(&mirror.path);
  > let held = Arc::clone(&locks.access).read_owned().await;
  > if self.missing(&mirror.path, wants).await.ok()?.is_empty() {
