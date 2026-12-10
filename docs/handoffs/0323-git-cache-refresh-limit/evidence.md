# Evidence: #323 bounded Git cache refresh (F, Phase 6)

Facts in unchanged code that the change, or T's tests, rely on.

- **Fact:** a `NotReady` the store returns becomes the reason text of a declined fetch, so the new `OverLimit`/`Busy` variants reach the pass-through path with their `Display` text and need no new channel.
  **Source:** `crates/gridops-host-agent/src/git_cache/proxy.rs:98-102`
  **Verbatim excerpt:**
  > impl From<store::NotReady> for Declined {
  >     fn from(not_ready: store::NotReady) -> Self {
  >         Self::Fetch(not_ready.to_string())
  >     }
  > }

- **Fact:** a declined fetch is passed to GitHub with its reason.
  **Source:** `crates/gridops-host-agent/src/git_cache/proxy.rs:165-170`
  **Verbatim excerpt:**
  > Ok(response) => return response,
  > Err(Declined::NotAFetch) => None,
  > Err(Declined::Fetch(why)) => Some(why),
  > };
  > self.pass_through(parts, reqwest::Body::from(body), why.as_deref())
  > .await

- **Fact:** the pass-through logs that reason at info, naming the request path (`/acme/widgets/git-upload-pack`), so with the `OverLimit` text it is a second info line that names the repository and the word "limit" (AC1's log check, reading 3).
  **Source:** `crates/gridops-host-agent/src/git_cache/proxy.rs:418-423`
  **Verbatim excerpt:**
  > if let Some(why) = why {
  >     tracing::info!(
  >         "Git cache: passed a fetch of {} to GitHub ({why}): {}",
  >         parts.uri.path(),
  >         response.status()
  >     );

- **Fact:** `Store::ready` is called only from a job's fetch, and `Store::used` only after the mirror served a job, so the job clock that `ready` and `used` now write is never written by a warm-up or maintenance (AC4 bullet 2: a warm-up is not a use).
  **Source:** `crates/gridops-host-agent/src/git_cache/proxy.rs:235-248`
  **Verbatim excerpt:**
  > let held = self
  >     .store
  >     .ready(mirror, &fetch.wants, fetch.history, credential.as_ref())
  >     .await?;
  > ...
  > self.store.used(&mirror.path, &fetch.wants);
  > Ok(response)

- **Fact:** the warm-up's listing goes through the proxy's existing upstream client: no redirects, a 30 s connect timeout, and the test CA as its only trust root when one is configured (so the stand-in GitHub is reachable in tests).
  **Source:** `crates/gridops-host-agent/src/git_cache/proxy.rs:136-145`
  **Verbatim excerpt:**
  > let mut client = reqwest::Client::builder()
  >     .redirect(reqwest::redirect::Policy::none())
  >     .connect_timeout(Duration::from_secs(30));
  > if let Some(ca_file) = ca_file {
  >     let pem = std::fs::read(ca_file)
  >         .with_context(|| format!("cannot read {}", ca_file.display()))?;
  >     client = client.tls_certs_only(reqwest::Certificate::from_pem_bundle(&pem)?);
  > }

- **Fact:** the warm-up backoff reuses `backoff(attempt, first, cap)`, which doubles from `first` and saturates at `cap` (no overflow for any `attempt`).
  **Source:** `crates/gridops-host-agent/src/git_cache/mod.rs:347-352`
  **Verbatim excerpt:**
  > fn backoff(attempt: u32, first: Duration, cap: Duration) -> Duration {
  >     1_u32
  >         .checked_shl(attempt)
  >         .and_then(|factor| first.checked_mul(factor))
  >         .map_or(cap, |wait| wait.min(cap))
  > }

- **Fact:** `forget(path, None)`, which now also drops a mirror's job clock and tallies, is called on eviction and when a rebuild swaps a new mirror in.
  **Source:** `crates/gridops-host-agent/src/git_cache/maintenance.rs:267` and `crates/gridops-host-agent/src/git_cache/store.rs:936`
  **Verbatim excerpt:**
  > store.forget(&mirror, None);
  >
  > self.forget(path, None);

- **Fact:** a refresh's (and so a warm-up's) `git fetch` gets git's own user agent: the cache's `git` runs with the agent user's and the system's git config blanked, so the job's `http.userAgent` (which the stand-in uses to tell a job's request from the cache's own) never applies to it.
  **Source:** `crates/gridops-host-agent/src/git_cache/store.rs:1564-1579`
  **Verbatim excerpt:**
  > /// `git` from PATH, shielded from the agent user's and the system's git
  > /// configuration and from any `GIT_*` variable the agent was started with
  > ...
  >         .env("GIT_CONFIG_NOSYSTEM", "1")
  >         .env("GIT_CONFIG_GLOBAL", "/dev/null")
  >         .env("GIT_TERMINAL_PROMPT", "0")
