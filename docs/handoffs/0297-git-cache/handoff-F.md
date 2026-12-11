# Handoff-F: Phase 6 - Per-machine Git cache for ephemeral runners (#297)

**Date:** 2026-12-09
**Branch:** feat/297-git-cache (base b1771d8, T-red's PASS)
**Issue:** #297

## What was done
- `crates/gridops-host-agent/src/git_cache/mod.rs` (new): the public surface that T's contract fixes. It has `Config::new` / `with_upstream` / `with_max_bytes`, `start`, `Handle` (`listen_addr`, `is_up`, `runner_args`), the `mirror_path` re-export, and the `GIB` / `DEFAULT_MAX_BYTES` constants. It also holds the CONNECT listener: it accepts only `CONNECT github.com:443`, answers anything else with 403 or 405, and terminates TLS inside the tunnel. A liveness flag is cleared if the accept loop ever ends.
- `git_cache/tls.rs` (new): the per-machine CA. `ca.pem` is 0644 and is written in place. `ca-key.pem` is 0600 and is opened with mode 0600, so it is never readable by others, not even for a moment. A restart reloads the CA with `Issuer::from_ca_cert_pem`. A fresh `github.com` leaf is made on every start. The rustls `ServerConfig` is built with `builder_with_provider(aws_lc_rs)` and ALPN `http/1.1`.
- `git_cache/protocol.rs` (new): parses protocol v2 pkt-lines and decides which requests the cache may serve. Only `command=fetch` qualifies, with `deepen 1`, at least one want, and nothing outside an allow-list of capabilities and arguments. Anything else goes to GitHub.
- `git_cache/proxy.rs` (new): routes requests inside the tunnel.
  - **Authorization check:** `GET info/refs?service=git-upload-pack` with the job's header. A yes is remembered for 5 min under a SHA-256 of the header and the repository. A 401, 403 or 404 is relayed with its status, `WWW-Authenticate`, `Content-Type` and body.
  - **Serving:** `upload-pack` output is streamed through a channel body. The mirror's read lock is held until the pack is sent.
  - **Pass-through:** every other request goes upstream through reqwest, with hop-by-hop headers stripped, no redirects followed and nothing decompressed. A gzipped upload-pack body is gunzipped first so it can be classified and served.
- `git_cache/store.rs` (new): `mirror_path` validation (AC5) and the per-mirror locks: a `refresh` mutex, plus an `access` RwLock that serving and refreshing share and maintenance takes exclusively. It also has:
  - `ready()`: checks that the wants are present, otherwise runs one shared refresh in a detached task, then checks again;
  - `refresh()`: `git fetch --depth=1 --no-tags <url> +<sha>:refs/gridops/want/<sha>`, with the header passed only through `GIT_CONFIG_*` env;
  - mirror creation, done atomically as staging then rename;
  - the `git()` helper, shaped like `docker()`, which shields the child from all `GIT_*` env and from system and global config.
- `git_cache/maintenance.rs` (new): runs hourly. It drops want refs not served for 7 days, runs `git gc --prune=now` under the exclusive lock on mirrors that changed, and evicts whole mirrors, least recently used first (by the mtime of a `gridops-used` marker), while the cache is over the size limit.
- `crates/gridops-host-agent/src/docker.rs`: adds a `git_cache` field, `with_git_cache(handle)` as a `#[must_use]` builder, and `runner_args()` added in the GitHub branch of `start` only, and only while `is_up()`.
- `crates/gridops-host-agent/src/main.rs`: adds `start_git_cache()`, called only in `serve`'s in-process branch, plus `host_runtime_with(Option<Handle>)`. With `GRIDOPS_AGENT_HELPER_SOCKET` set, the agent logs a warning and does not start the cache. A bad address or a failed start is logged and the agent runs without the cache. The module docs list both settings.
- `crates/gridops-host-agent/src/lib.rs`: adds `pub mod git_cache;` and changes the "never accepts inbound connections" statement to name the opt-in exception.
- `Cargo.toml`: adds `flate2`, `http-body-util`, `hyper`, `hyper-util`, `rcgen` (0.14.9, `aws_lc_rs`/`crypto`/`pem`/`x509-parser`) and `tokio-rustls` to `[workspace.dependencies]`.
- `crates/gridops-host-agent/Cargo.toml`: the new dependencies, each `.workspace = true`. T's `[dev-dependencies]` block is removed because every entry in it is now a normal dependency with the same features (A warn 5).
- `Cargo.lock`: one line, `flate2` added to the agent's dependency list. No version moves and no new packages.
- `docs/fleet-agent.md`: a "Git cache" section covering how it works, what is cached and what passes through, security, how to turn it on, and disk use. Also two rows in the settings table, the state-dir row, and the intro's "Nothing connects in" statement changed to name the exception.
- `CHANGELOG.md`: an Unreleased → Added entry.

## Design decisions
- **The auth check reuses git's own `info/refs`.** Each client fetch starts with `GET info/refs?service=git-upload-pack`, which the cache passes through. A 2xx answer to that call is recorded as the positive check for that header and repository: it is the same request the brief specifies for the check, made with the same header. That saves one round trip to GitHub per job (160 ms on the lossy host). An explicit check is still made whenever no fresh yes is on record, as in T's direct-POST test.
- **The check runs before the refresh**, so a refused token never triggers a fetch into a mirror. Any answer other than 2xx, 401, 403 or 404, and any network error, is treated as "unknown", and the request is passed through, so the client gets GitHub's own answer.
- **The refresh runs in its own spawned task**, which holds the refresh mutex and the mirror's read guard. If the job that started it disconnects, the jobs waiting on it still get it. The guard goes back to the caller for serving, or is dropped if nobody waits. Each waiter checks again for the wants after it gets the mutex, so concurrent jobs share one refresh (AC4).
- **Upload-pack's first chunk is read before answering.** If upload-pack exits without output, the request is passed through to GitHub instead of being answered with an empty 200.
- **The fetch arguments are an allow-list** (`want`, `have`, `shallow`, `deepen 1`, `done`, `thin-pack`, `no-progress`, `include-tag`, `ofs-delta`, `sideband-all`, `wait-for-done`), not a deny-list of the brief's exclusions. Anything new in a later git version is passed through rather than guessed at.
- **gzip**: git gzips upload-pack bodies over 1 KiB (a persistent runner with history sends many `have` lines). `flate2` is already in `Cargo.lock` and pure Rust (miniz_oxide). Without it those fetches would always pass through, so it was added, and decompression is capped at 64 MiB.
- **The CA is reloaded from its certificate** (`rcgen`'s `x509-parser` feature, already in the lock) rather than by rebuilding identical parameters. A rebuilt DN that drifted from the stored certificate would break every checkout on the machine without any error from the cache.
- **gc runs only on mirrors that changed** (were refreshed, or had refs dropped) since the last pass, not on every mirror every hour. This is still "hourly gc under the exclusive lock", without repacking an unchanged mirror of several hundred MB each hour.
- **Last-served times are kept in memory.** A want ref the agent has no record of (one fetched before a restart) counts as served at agent start. A ref is recorded when it is fetched, so a new ref is never dropped before it is served. LRU for eviction uses a marker file's mtime, which survives restarts.
- **The refresh has a 60-minute timeout.** A first depth-1 fetch of a large repository over the lossy host's uplink (about 270 MB at about 57 KB/s) takes over an hour, so it can still time out there. In that case the fetch passes through, and the mirror fills once the uplink is less busy.
- **Upstream reqwest client:** `redirect::Policy::none()`, a 30 s connect timeout and no total timeout, because pass-through packs stream. `with_upstream`'s CA replaces the roots through `tls_certs_only`, and the refresh child gets it as `http.sslCAInfo`. The client honours the environment's proxy variables, as reqwest does by default, so an agent behind an HTTPS proxy keeps working.

## Reuse / extend-vs-new
- **Extended `DockerRuntime`** with a `with_git_cache` builder, following the `Supervisor::with_*` pattern, as A warn 2 says. `new(network, socket)` is unchanged.
- The mount follows `shared_socket_args`'s `--mount …,readonly` rule. The `git()` helper is modeled on `docker()`, the per-repository locks on `externals_lock` and `release_lock`, and the outbound client on `client.rs` and `native.rs` (reqwest with rustls).
- **The `git_cache` module is new**, as the brief's Work list and A's PASS specify (`crates/gridops-host-agent/src/git_cache/`). No analogous inbound or proxy code exists in the crate to extend.

## Architecture notes for A
- **Layers touched:** the host-agent crate only. There is no change to `gridops-core`, `HelperRequest`, the journal, the server or the protocol (A warn 1).
- **New inbound listener:** the crate's first. It is opt-in, runs only in `serve`'s in-process branch, and is documented in `lib.rs`, `main.rs` and `fleet-agent.md` (A warn 7).
- **New dependencies:** hyper (http1, server), hyper-util (tokio), http-body-util, tokio-rustls (aws_lc_rs, tls12), rcgen 0.14.9 and flate2. All are workspace deps and all were already in the lock. Hyper is used for the inbound side only; every upstream call goes through reqwest (A warn 4).
- **TLS provider:** aws-lc-rs, named explicitly; no process default is installed (A warn 5).
- **Secrets:** the job header is held as a `HeaderValue` marked sensitive, or as a `SecretString` for the refresh. No struct that carries it derives `Debug`, it is never logged, and it reaches the child only through env (A warn 6).
- **Public API added:** `gridops_host_agent::git_cache::{Config, Handle, start, mirror_path, GIB, DEFAULT_MAX_BYTES}` and `DockerRuntime::with_git_cache`.

## Deviations from spec / wireframe
- **gc only on changed mirrors** (see Design decisions). The brief says the hourly pass "drops … then runs `git gc --prune=now`". It now runs on mirrors that a refresh or a dropped ref changed since the last pass. An unchanged mirror has nothing for gc to prune.
- **The `info/refs` pass-through counts as the authorization check** (see Design decisions). It is the brief's check, observed rather than repeated.
- **`flate2` was added** beyond the brief's dependency list, for gzipped upload-pack requests.
- **The Docker network concern** (A warn 2) is documented, not checked in `start`. Whether a profile's network reaches the listen address depends on host firewall rules, which the agent cannot see.
- No wireframe (no UI).

## Tier 1 self-check (incl. tests now GREEN)
Every command below ran through the run's build env and the process guard, with CI's toolchain (rustc 1.98.1).
```
cargo fmt --all -- --check                                                                  -> clean (FMT-OK)
cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl   -> exit 0
cargo test -p gridops-host-agent --locked --test git_cache --test docker_runtime --test docker_gitlab
  docker_gitlab   11 passed (incl. a_gitlab_runner_never_gets_the_git_cache)
  docker_runtime   3 passed (incl. a_github_runner_gets_the_git_cache_through_its_environment_and_only_the_ca_certificate,
                             a_runner_container_is_created_with_the_flags_its_image_needs)
  git_cache        7 passed (a_shallow_fetch_is_served_from_the_mirror_and_its_repeat_never_reaches_github,
                             a_commit_pushed_after_the_mirror_was_filled_is_fetched_and_refs_are_never_stale,
                             a_token_github_refuses_is_refused_as_github_answers_and_nothing_comes_from_the_mirror,
                             a_fetch_without_depth_1_is_passed_through_to_github,
                             concurrent_fetches_of_one_missing_commit_share_one_refresh,
                             no_token_reaches_a_log_line_a_childs_arguments_or_a_file,
                             owner_and_repository_names_outside_githubs_character_set_are_refused)
git_cache repeated 3 more times: 7 passed each time (about 2.4 s each)
cargo test --workspace --locked                                                             -> exit 0, every suite ok
  (host-agent lib 30, dispatch 8, version 1; api 194+42+156; core 437 + integration suites; manager 117;
   reconciler 172; tart-agent 54; agent 41)
```
**A scratch probe beyond the tests** ran from a copy of the workspace in `$TMPDIR`, removed afterwards; nothing was written in the worktree.
- `start` ran twice on one root: the second start reloaded the CA, and `openssl s_client -proxy … -connect github.com:443 -CAfile ca.pem -verify_return_error` returned `Verify return code: 0 (ok)` against the reloaded issuer.
- A CONNECT to `example.com:443` was refused, and the log shows `refused a tunnel to example.com:443`.
- With runner-style `GIT_CONFIG_*`, a depth-1 fetch of `octocat/Hello-World@7fd1a60` from **real GitHub** used the production upstream and system roots. It made one refresh (0.4 s) and was served from the mirror. A second client was served from the mirror, and `git fsck` was clean. The `info/refs` pass-through supplied the authorization, so no separate check was made.

## Evidence appendix
`docs/handoffs/0297-git-cache/evidence.md`:
- the GitLab early return in `start`;
- the `--mount … readonly` rule;
- the systemd unit running `run` in-process with a 0700 state directory.

## Tests that look wrong (for T)
None. Every authored test passes against the implementation as written, and none was edited. `cargo fmt --all` left the test files unchanged.

## Known issues
- **Untested by design (per T's list):**
  - the `main.rs` wiring (serve-only, the helper-socket warning);
  - the `is_up` liveness gate;
  - the 5-minute TTL;
  - hourly maintenance and LRU eviction;
  - the gzip request path;
  - filter and `deepen-since` pass-through.
  
  The gzip path is the one that would bite in production if wrong: persistent runners whose history makes the request over 1 KiB. If decoding failed, those requests would be passed through, not broken.
- **The refresh timeout (60 min)** can be hit by a first fetch of a very large repository over a saturated uplink. Those jobs then pass through as today.
- **A job's own `env: GIT_CONFIG_COUNT`** in a workflow step would replace the runner's, and that step's git would bypass the cache. It is not broken; it just goes straight to GitHub. The docs do not mention this.

## Files changed
- Cargo.toml
- Cargo.lock
- CHANGELOG.md
- crates/gridops-host-agent/Cargo.toml
- crates/gridops-host-agent/src/lib.rs
- crates/gridops-host-agent/src/main.rs
- crates/gridops-host-agent/src/docker.rs
- crates/gridops-host-agent/src/git_cache/mod.rs
- crates/gridops-host-agent/src/git_cache/tls.rs
- crates/gridops-host-agent/src/git_cache/protocol.rs
- crates/gridops-host-agent/src/git_cache/proxy.rs
- crates/gridops-host-agent/src/git_cache/store.rs
- crates/gridops-host-agent/src/git_cache/maintenance.rs
- docs/fleet-agent.md
