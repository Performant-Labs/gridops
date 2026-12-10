# Evidence: #315 (source facts outside the diff)

## F (Phase 6)

- **Fact:** every `NotReady` a store returns, the three new ones included, becomes the reason in the pass-through line through its `Display`; the proxy does not match on variants.
  **Source:** `crates/gridops-host-agent/src/git_cache/proxy.rs:87-91`
  **Verbatim excerpt:**
  > impl From<store::NotReady> for Declined {
  >     fn from(not_ready: store::NotReady) -> Self {
  >         Self::Fetch(not_ready.to_string())
  >     }
  > }

- **Fact:** a declined fetch is passed to GitHub with its body as it came, and the job gets GitHub's answer; this is how "a history fetch while the mirror is unverified goes to GitHub" is served.
  **Source:** `crates/gridops-host-agent/src/git_cache/proxy.rs:143-149`
  **Verbatim excerpt:**
  > let why = match self.from_mirror(&parts, &mirror, &body).await {
  >     Ok(response) => return response,
  >     Err(Declined::NotAFetch) => None,
  >     Err(Declined::Fetch(why)) => Some(why),
  > };
  > self.pass_through(parts, reqwest::Body::from(body), why.as_deref())
  >     .await

- **Fact:** `history` (which decides whether a fetch needs a verified mirror) is true for every fetch shape but depth 1.
  **Source:** `crates/gridops-host-agent/src/git_cache/protocol.rs:253`
  **Verbatim excerpt:**
  > history: !matches!(depth, Depth::One),

- **Fact:** config passed to `git()`/`command()` reaches git only through its environment (`GIT_CONFIG_COUNT`/`KEY_n`/`VALUE_n`), so the per-call `repack.writeBitmaps=false` on maintenance's gc and `pack.useBitmaps=false` in `UPLOAD_PACK_CONFIG` (for upload-pack and the check's pack-objects) are in effect for that command whatever the mirror's own config says.
  **Source:** `crates/gridops-host-agent/src/git_cache/store.rs:1241-1249`
  **Verbatim excerpt:**
  > .env("GIT_CONFIG_NOSYSTEM", "1")
  > .env("GIT_CONFIG_GLOBAL", "/dev/null")
  > .env("GIT_TERMINAL_PROMPT", "0")
  > .env("GIT_CONFIG_COUNT", config.len().to_string());
  > for (index, (key, value)) in config.iter().enumerate() {
  >     command
  >         .env(format!("GIT_CONFIG_KEY_{index}"), key)
  >         .env(format!("GIT_CONFIG_VALUE_{index}"), value);
  > }

- **Fact:** a refresh holds the mirror's shared `access` lock (`held`) for the whole fetch, inside its task, so the rebuild's swap, which takes the exclusive lock, never renames a mirror a refresh is writing into.
  **Source:** `crates/gridops-host-agent/src/git_cache/store.rs:416-426`
  **Verbatim excerpt:**
  > let task = tokio::spawn({
  >     let (store, mirror, credential) =
  >         (Arc::clone(self), mirror.clone(), credential.cloned());
  >     async move {
  >         let result = store
  >             .refresh(&mirror, &fetch, history, credential.as_ref())
  >             .await;
  >         drop(refreshing);
  >         (result, held)
  >     }
  > });

- **Fact:** eviction calls `forget(path, None)` after removing a mirror, which now also drops the mirror's verification record (handoff-A finding 5).
  **Source:** `crates/gridops-host-agent/src/git_cache/maintenance.rs:262-265`
  **Verbatim excerpt:**
  > let removing = mirror.clone();
  > match tokio::task::spawn_blocking(move || std::fs::remove_dir_all(removing)).await {
  >     Ok(Ok(())) => {
  >         store.forget(&mirror, None);
