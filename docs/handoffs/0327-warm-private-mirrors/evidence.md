# Evidence: #327 Warm private Git cache mirrors with an in-memory GitHub App token

Facts in unchanged code that the #327 change and its tests rely on.

## F (Phase 6)

- **Fact:** the credential a refresh is given reaches `git fetch` only as an `http.extraheader` config entry, never an argument, a URL or a file.
  **Source:** `crates/gridops-host-agent/src/git_cache/store.rs:1151-1156`
  **Verbatim excerpt:**
  > ```rust
  >         if let Some(credential) = credential {
  >             config.push((
  >                 "http.extraheader",
  >                 format!("Authorization: {}", credential.expose_secret()),
  >             ));
  >         }
  > ```

- **Fact:** that config is passed to the one `git` child through `GIT_CONFIG_KEY_n`/`GIT_CONFIG_VALUE_n` environment variables, after every inherited `GIT_*` variable (a `GIT_TRACE_CURL`, say) is removed.
  **Source:** `crates/gridops-host-agent/src/git_cache/store.rs:1592-1608`
  **Verbatim excerpt:**
  > ```rust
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
  >     for (index, (key, value)) in config.iter().enumerate() {
  >         command
  >             .env(format!("GIT_CONFIG_KEY_{index}"), key)
  >             .env(format!("GIT_CONFIG_VALUE_{index}"), value);
  >     }
  > ```

- **Fact:** a refresh hands the credential it was given to `fetch` unchanged, so `Store::warm`'s new parameter reaches the same env-only path.
  **Source:** `crates/gridops-host-agent/src/git_cache/store.rs:1077-1079`
  **Verbatim excerpt:**
  > ```rust
  >         let mut result = self
  >             .fetch(&mirror.path, mirror, &fetched, depth, credential)
  >             .await;
  > ```

- **Fact:** a warm-up that ends in `Outcome::Failed` (a refusal of the App's token, or a failed mint) backs off by #324's doubling and is logged as a warning that names the repository and the error with `{error:#}`, which carries the status the new error names.
  **Source:** `crates/gridops-host-agent/src/git_cache/warm.rs:262-272`
  **Verbatim excerpt:**
  > ```rust
  >         Outcome::Failed(error) => {
  >             warmth.failures = warmth.failures.saturating_add(1);
  >             let failures = store.warm_ended(&mirror.path, true);
  >             let next = wait(interval, warmth.failures);
  >             warmth.due = now.checked_add(next);
  >             tracing::warn!(
  >                 "Git cache: warming {name} failed after {took:.1}s ({} in a row, {failures} since the agent started); the next warm-up in {:.1}s: {error:#}",
  >                 warmth.failures,
  >                 next.as_secs_f64()
  >             );
  >         }
  > ```

- **Fact:** the wait after the n-th failure in a row is the interval doubled n - 1 times, up to 30 minutes.
  **Source:** `crates/gridops-host-agent/src/git_cache/warm.rs:311-318`
  **Verbatim excerpt:**
  > ```rust
  > fn wait(interval: Duration, failures: u32) -> Duration {
  >     let base = match failures.checked_sub(1) {
  >         None => interval,
  >         Some(doublings) => super::backoff(doublings, interval, BACKOFF_CAP.max(interval)),
  >     };
  >     let quarter = u64::try_from(base.as_millis() / 4).unwrap_or(u64::MAX);
  >     base.saturating_add(Duration::from_millis(rand::rng().random_range(0..=quarter)))
  > }
  > ```
