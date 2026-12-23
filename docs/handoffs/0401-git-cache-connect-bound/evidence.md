# Evidence: #401

- **Fact:** Every `GIT_*` variable the agent was started with is removed before the cache sets its own, so only the
  cache's trace settings reach its `git fetch`; the proxy variables are left in place.
  **Source:** `crates/gridops-host-agent/src/git_cache/store.rs:2063-2069`
  **Verbatim excerpt:**
  > fn command(config: &[(&str, String)]) -> Command {
  >     let mut command = Command::new("git");
  >     for (name, _) in std::env::vars_os() {
  >         if name.to_string_lossy().starts_with("GIT_") {
  >             command.env_remove(name);
  >         }
  >     }

- **Fact:** A mint that fails to send returns the `reqwest::Error` itself, so `app.rs` can downcast it and ask
  `is_connect`.
  **Source:** `crates/gridops-core/src/github.rs:579-581`
  **Verbatim excerpt:**
  >     .send()
  >     .await
  >     .map_err(reqwest::Error::without_url)?;

- **Fact:** A job's wait on a refresh ends at the request limit whatever the refresh is doing, so a refresh that keeps
  trying new connections does not hold the job longer.
  **Source:** `crates/gridops-host-agent/src/git_cache/store.rs:739-742`
  **Verbatim excerpt:**
  >         if let Ok(done) = tokio::time::timeout_at(deadline, waiting).await {
  >             return Ok(done);
  >         }
  >         let limit = self.request_limit;
