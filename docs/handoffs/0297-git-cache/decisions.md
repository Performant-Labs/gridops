## Phase 3 Architecture (A, up-front plan review) - 2026-12-09T22:05:45+00:00
- **Decided:** PASS, with 0 block and 8 warn findings (docs/handoffs/0297-git-cache/handoff-A.md).
  - (1) The cache runs only in `serve`, the unprivileged network-facing process. With `GRIDOPS_AGENT_HELPER_SOCKET` set it is not started (one warning is logged) and `HelperRequest` is unchanged. `probe` and `helper` never start it. Its failures never end `serve`.
  - (2) The seam is `DockerRuntime::with_git_cache(handle)`, with `new(network, socket)` unchanged. The handle carries the listen address, the CA certificate path, a liveness flag and a pure `runner_args()`. It is applied in the GitHub branch of `start` only.
  - (3) The CA certificate is mounted with `--mount type=bind,…,readonly`, not `-v`. The certificate is 0644 and the key 0600.
  - (4) reqwest makes every upstream call; hyper and hyper-util serve only the inbound side. Raw hyper, not axum.
  - (5) TLS uses an explicit `builder_with_provider` (aws-lc-rs) and never installs a process default. rcgen uses the matching provider feature. The new dependencies go in `[workspace.dependencies]`.
  - (6) The job header is a `SecretString` or redacting newtype. A `git()` helper is shaped like `docker()`, and the header reaches the child only through its environment. Requests log at debug.
  - (7) The "never accepts inbound connections" statements in `lib.rs:1-8` and `fleet-agent.md:4-5` are amended, along with the settings list in `main.rs`, the state-dir row and a CHANGELOG Unreleased/Added entry. The docs warn against `0.0.0.0` and say that persistent runners must be recycled when the setting changes.
  - (8) Module layout: `git_cache/mod.rs`, unit tests in `*_tests.rs`, the end-to-end test in `tests/git_cache.rs`, the root at `state_dir()?.join("git-cache")` (no core constant), and per-repository locks owned by the cache.
- **Assumed:**
  - With no `survey.md`, the brief's Work list plus the externals cache (#126) and `NativeRuntime`'s release cache serve as the Reuse map.
  - Production Linux agents run `run` in-process (`deploy/systemd/gridops-host-agent.service` has no helper socket), so running without the cache in helper mode loses nothing in practice.
  - reqwest 0.13's `rustls` feature uses aws-lc-rs.
- **Hedged:**
  - Warn 5: it is inferred from `Cargo.lock` (rustls depends on both `aws-lc-rs` and `ring`) and from rustls 0.23's rule for choosing a default provider that a workspace build enables both providers. `cargo tree` could not run offline (the git dependency `agent-runtime` is not cached), so the feature resolution was not confirmed.
  - Warn 2's point about the network: whether a profile's custom Docker network can reach a docker0 address depends on host firewall rules. Not tested.
- **Evidence:**
  - Read: the brief; `lib.rs`, `main.rs`, `helper.rs`, `runtime.rs`, `docker.rs` (`start`, `create_args`, `start_gitlab`, the externals cache, `docker()`), `native.rs`, `supervisor.rs` (builders), `client.rs`, `activity.rs` and `tests/docker_runtime.rs` in `crates/gridops-host-agent`; `docs/fleet-agent.md`; `deploy/systemd/gridops-host-agent.service`; `Cargo.toml`; `Cargo.lock`; `.github/workflows/release.yml` and `ci.yml`; `CHANGELOG.md` and commit 1ce8a78; `docs/handoffs/126/handoff-A.md`.
  - `git worktree list`: no other worktree.

## Phase 4 Tester (T, RED) - 2026-12-09
- **Decided:**
  - **RED is valid.** It is a compile RED on the contract items (`git_cache::{Config, start, Handle, mirror_path}`, `DockerRuntime::with_git_cache`). Behind it, each test fails on its own assertion against stub v1 (today's behaviour) and against stub v3 (a pass-through-only proxy).
  - **10 tests in total.** 7 are new in `tests/git_cache.rs`: 6 end to end with real `git` plus the AC5 unit test. 1 is new in `tests/docker_runtime.rs` (AC1 + AC2). 1 is a new GitLab guard. 1 is an extended AC1 guard.
  - **AC2 is pinned as a difference.** The cached `docker create` arguments, minus the `GIT_CONFIG_*` pairs and the mount pairs, must equal the plain ones. Then the exact `--mount …,readonly` string and the two key/value pairs (in either index order) are checked.
  - **The AC3 refusal is tested with a direct v2 upload-pack POST through the proxy**, not with `git`, because git always calls `info/refs` first. A valid-token request is the positive control. `READER` is accepted for widgets first, so that an auth cache keyed only by the header fails.
  - **AC4 and AC6 count refreshes from a recording `git` on PATH**, and AC6 checks every argv it logs for the token.
  - **rcgen is a dev-dependency at 0.14.9.** 0.14.10 and later would raise the locked aws-lc-rs 1.17.3 to 1.19.
- **Assumed:**
  - The cache runs `git` from PATH, as `docker()` does.
  - The CA certificate is at `root/ca.pem`.
  - `with_upstream`'s `ca_file` replaces the roots for both reqwest and the refresh child.
  - `listen_addr()` reports the bound port when the listen address has port 0.
  - "No upload-pack call upstream" means no `command=fetch` call. ls-refs is passed through by design. The probe showed that an OID-only fetch makes no ls-refs call.
- **Hedged:**
  - No reference implementation of the whole cache was built. The serve, refresh and auth-check assertions have been shown to fail, but not yet to pass. If a test turns out to be wrong, it is fixed in Phase 6.
  - The AC4 overlap relies on a 2 s upstream delay. The "exactly one refresh" assertion holds even when the jobs don't overlap.
- **Evidence:**
  - `handoff-T-red.md`: the compile errors, the stub v1 and v3 failure lines, the `-v` mutation, the probe of the stand-in GitHub, and clippy clean on CI's rustc 1.98.1.

## Phase 6 Feature Implementor (F) - 2026-12-09
- **Decided:**
  - **Implemented the cache as `git_cache/{mod,tls,protocol,proxy,store,maintenance}.rs`**, following A's seams. It starts only in `serve`'s in-process branch. `DockerRuntime::with_git_cache` adds `runner_args()` in the GitHub branch only, and only while `is_up()`. Upstream calls go through reqwest, inbound through raw hyper. The rustls provider is aws-lc-rs, named explicitly. The header is held as a sensitive `HeaderValue` or a `SecretString` and reaches `git fetch` through env only.
  - **GitHub's 2xx to git's own passed-through `info/refs?service=git-upload-pack` counts as the authorization check** for that header and repository. An explicit check is made whenever no yes is on record, and it runs before any refresh.
  - **One refresh per repository at a time**, run in a detached task that holds the refresh mutex and the read guard. Each waiter checks the wants again after it gets the mutex.
  - **Classification is an allow-list** of v2 fetch capabilities and arguments. gzipped request bodies are decoded with flate2 (already in the lock).
  - **The CA is reloaded with `Issuer::from_ca_cert_pem`** (rcgen `x509-parser`, already in the lock), so the leaf always chains to the mounted `ca.pem`.
  - **Hourly gc only on mirrors a refresh or a dropped ref changed.** LRU eviction uses a `gridops-used` marker's mtime.
  - **T's `[dev-dependencies]` were folded into the workspace dependencies**, since each is now a normal dependency with the same features.
- **Assumed:**
  - The hosts' `git` is 2.31 or newer (it needs `GIT_CONFIG_COUNT` for the refresh).
  - A want commit present in a mirror has its full tree, because every commit is fetched at depth 1.
  - Last-served times can live in memory: a ref with no record counts as served at agent start.
- **Hedged:**
  - The gzip request path, the TTL, maintenance and eviction, and the main.rs wiring have no automated test (T's list). The gzip path fails safe: a decode failure passes the request through.
  - The 60-minute refresh timeout may be hit by a first fetch of a large repository over a saturated uplink.
- **Evidence:**
  - `handoff-F.md` Tier 1: fmt is clean; CI's clippy exits 0; the 10 target tests are GREEN, and `git_cache` passed 3 more repeats; `cargo test --workspace --locked` exits 0.
  - A scratch probe (in `$TMPDIR`): the CA reloads and verifies under openssl; a non-GitHub CONNECT is refused; a real-GitHub depth-1 fetch is refreshed once and served from the mirror twice, and `fsck` is clean.
  - `evidence.md`: 3 source facts.

## T (Phase 7, GREEN + Tier 2)
- **Decided:** PASS. The authored suite is GREEN (git_cache 7, docker_runtime 3, docker_gitlab 11); no test was changed.
- **Decided:** two mutations in a scratch copy (skip the authorization check; drop refresh serialization) each fail the test that pins them and no other.
- **Assumed:** the one `gridops-api` failure in the first full workspace run is load-related flakiness: that crate is untouched by the diff, the test passed 3 of 3 alone, and a second full run had no failure.
- **Hedged:** gzip path, TTL, maintenance/eviction and `main.rs` wiring remain untested (listed in the RED handoff).
- **Evidence:** `handoff-T-green.md`; evidence.md excerpts verified against source.

## A (Phase 7, anti-duplication gate)
- **Decided:** PASS. F extended `DockerRuntime` (`with_git_cache` builder, one addition in the GitHub branch of `start`) and put the new inbound proxy, CA, mirror store and maintenance in the module the brief names; the crate had nothing analogous to extend.
- **Decided:** `git()` beside `docker()`, a local `lock()` and `size()` are warn only: each is module-private and differs in purpose from its neighbour.
- **Evidence:** `handoff-A-dup.md`; diff `decc23d..28301e9` read for docker.rs, lib.rs, main.rs, Cargo files and `git_cache/store.rs`, `maintenance.rs`.
