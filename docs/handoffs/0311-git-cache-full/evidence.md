# Evidence: #311 (unchanged source the diff relies on)

## F (Phase 6)

- **Fact:** A mirror's on-disk config is written only when the mirror is created, and holds only `allowAnySHA1InWant` for upload-pack. A mirror already on disk would therefore never get a new upload-pack setting written there, which is why `upload_pack()` now passes its settings on every call.
  **Source:** `crates/gridops-host-agent/src/git_cache/store.rs:401-405`
  **Verbatim excerpt:**
  > ```
  >         config
  >             .write_all(
  >                 b"[gc]\n\tauto = 0\n[maintenance]\n\tauto = false\n[uploadpack]\n\tallowAnySHA1InWant = true\n",
  >             )
  >             .await?;
  > ```

- **Fact:** `command(config)` sets each config pair only through the child's environment (`GIT_CONFIG_COUNT` / `GIT_CONFIG_KEY_n` / `GIT_CONFIG_VALUE_n`), after it strips every inherited `GIT_*` variable. `upload_pack()` now passes `UPLOAD_PACK_CONFIG` through this function, and the refresh passes the job's header through it as before.
  **Source:** `crates/gridops-host-agent/src/git_cache/store.rs:500-516`
  **Verbatim excerpt:**
  > ```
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

- **Fact:** Maintenance expires only refs under `WANT_REFS` (`refs/gridops/want/`) that were not served for `UNSERVED_FOR`. Because every refresh, including the one that makes a mirror whole, writes only there, eviction and expiry need no change for a whole mirror (A finding 7).
  **Source:** `crates/gridops-host-agent/src/git_cache/maintenance.rs:109-127`
  **Verbatim excerpt:**
  > ```
  >     let refs = git(
  >         &[
  >             git_dir[0],
  >             git_dir[1],
  >             "for-each-ref".as_ref(),
  >             "--format=%(refname)".as_ref(),
  >             WANT_REFS.as_ref(),
  >         ],
  >         &[],
  >         None,
  >         GIT_TIMEOUT,
  >     )
  >     .await?;
  >     let stale: Vec<String> = refs
  >         .lines()
  >         .filter_map(|name| name.strip_prefix(WANT_REFS))
  >         .filter(|sha| store.last_served(mirror, sha).elapsed() >= UNSERVED_FOR)
  > ```

- **Fact:** After a refresh, or after any want ref expires, maintenance runs `git gc --prune=now` on the mirror. On a whole mirror this is a full repack, which the docs now state.
  **Source:** `crates/gridops-host-agent/src/git_cache/maintenance.rs:150-157`
  **Verbatim excerpt:**
  > ```
  >     if store.take_refreshed(mirror) || !stale.is_empty() {
  >         git(
  >             &[
  >                 git_dir[0],
  >                 git_dir[1],
  >                 "gc".as_ref(),
  >                 "--quiet".as_ref(),
  >                 "--prune=now".as_ref(),
  > ```
