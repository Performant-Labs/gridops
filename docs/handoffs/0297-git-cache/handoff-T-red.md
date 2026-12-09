# Handoff-T-red: Phase 4 - Per-machine Git cache for ephemeral runners (#297)

**Date:** 2026-12-09
**Branch:** feat/297-git-cache (head 44f5399, A's PASS; no production code yet)
**Brief / wireframe reviewed:** `docs/handoffs/0297-git-cache/brief.md`, `docs/handoffs/0297-git-cache/handoff-A.md`, `docs/handoffs/0297-git-cache/decisions.md`. Wireframe: N/A (no UI).

## A precondition
Confirmed. A returned **PASS** on the plan (44f5399, `chore(#297): a -- verdict: PASS`), with 0 block and 8 warn findings. The tests follow A's seams:
- warn 2: `DockerRuntime::new(None, None)` is unchanged, `with_git_cache(handle)` adds the cache;
- warn 3: the exact `--mount type=bind,…,readonly` string;
- warn 4: upstream URL and trust roots are injectable;
- warn 8: the end-to-end test is in `tests/git_cache.rs`.

## Contract the tests fix (F must provide these names)
In Rust, a RED over new items starts as a compile RED (the #126, #140, #146 and #148 precedent). Until these items exist, `tests/docker_runtime.rs`, `tests/docker_gitlab.rs` and `tests/git_cache.rs` do not compile.

- `pub mod git_cache;` in `crates/gridops-host-agent/src/lib.rs`.
- `git_cache::Config::new(root: PathBuf, listen: SocketAddr) -> Config`.
  - `root` is the cache directory, `<state dir>/git-cache` in production. `start` creates it if it is missing.
  - The production upstream is `https://github.com` with the normal roots.
- `git_cache::Config::with_upstream(self, base_url: &str, ca_file: Option<PathBuf>) -> Config`.
  - The tests pass `&String` and `Some(PathBuf)`, so `impl Into<String>` / `AsRef<str>` also compile.
  - `ca_file` is a PEM file of root certificates that **replaces** the trust roots for every upstream connection. That covers reqwest's calls and also the refresh `git fetch` (for example `http.sslCAInfo` in that child's `GIT_CONFIG_*`).
  - A request path such as `/acme/widgets/info/refs` goes to `{base_url}/acme/widgets/info/refs`. A refresh fetches `{base_url}/<owner>/<repo>.git`.
- `git_cache::start(config).await -> Result<Handle, E>`, where `E` converts into `anyhow::Error`. It binds the listener; port 0 picks a free port.
- `git_cache::Handle: Clone`, with these methods:
  - `listen_addr(&self) -> SocketAddr`: the **bound** address.
  - `runner_args(&self) -> Vec<String>`: the `docker create` arguments, which are flag/value pairs: `-e GIT_CONFIG_…` and `--mount …`.
- `git_cache::mirror_path(root: &Path, owner: &str, repo: &str) -> Option<PathBuf>` (AC5). It returns `root/mirrors/github.com/<owner>/<repo>.git`, or `None` for a refused name. The router is expected to build every mirror path through it.
- `DockerRuntime::with_git_cache(self, handle: git_cache::Handle) -> Self`.
- **Behaviour the harness relies on:**
  - The cache runs `git` from PATH, as `docker()` runs `docker`, so the recording `git` sees every command it runs. Its own children (upload-pack and so on) may come from git's exec path.
  - The CA certificate is `root/ca.pem`, mode 0644. The key is a file under `root` with mode 0600.

## Tests authored
| Test | File | AC / behaviour | Tier, and why |
|---|---|---|---|
| `a_runner_container_is_created_with_the_flags_its_image_needs` (**extended**: `GIT_CONFIG`, `gridops-git-cache` forbidden) | `tests/docker_runtime.rs` | AC1. A runtime without the cache passes no git configuration and no cache mount. **Guard, green by design.** | Integration with the stand-in `docker`. It is the existing `docker create` argument test. |
| `a_github_runner_gets_the_git_cache_through_its_environment_and_only_the_ca_certificate` (new) | `tests/docker_runtime.rs` | AC1 + AC2. It runs the same Start through `new(None, None)` and through `new(None, None).with_git_cache(handle)`. Each `docker create` is recorded NUL-separated. It removes the cache's `-e GIT_CONFIG_*` pairs and any `--mount`/`-v`/`--volume` pair from the cached arguments, and what is left must **equal** the plain arguments. Every removed pair must come before the image. It then checks that:<br>- the mounts are exactly `--mount type=bind,source=<root>/ca.pem,target=/etc/gridops-git-cache/ca.pem,readonly`;<br>- the variables are `GIT_CONFIG_COUNT=2` plus two key/value pairs, in either index order: `http.https://github.com/.proxy = http://<bound addr>` and `http.https://github.com/.sslCAInfo = /etc/gridops-git-cache/ca.pem`;<br>- `ca.pem` is a certificate with no private key, mode 644;<br>- every file under `root` that holds a `PRIVATE KEY` is 600 and is named in no argument;<br>- no argument names `mirrors`. | Integration. These are the `docker create` arguments the AC names, with the cache started for real so that its files can be checked. |
| `a_gitlab_runner_never_gets_the_git_cache` (new) | `tests/docker_gitlab.rs` | Brief Work: "GitLab runners … unchanged". A runtime with the cache starts a GitLab runner with no `GIT_CONFIG`, no `gridops-git-cache` and no cache root in its arguments. **Guard**: RED only at compile. | Integration with the existing GitLab stand-in. |
| `a_shallow_fetch_is_served_from_the_mirror_and_its_repeat_never_reaches_github` | `tests/git_cache.rs` | AC3 (right tree; the second fetch makes no upload-pack call upstream). A depth-1 fetch through the cache checks out to exactly the upstream tree and is shallow. It makes **one** refresh (`fetch … refs/gridops/want/<sha>`). The mirror is bare, sits at `mirrors/github.com/acme/widgets.git` and holds the commit. A second job, with another valid token, gets the same tree with no new upload-pack fetch for the SHA at GitHub and no second refresh. | End to end with real `git`, which AC3 requires. |
| `a_commit_pushed_after_the_mirror_was_filled_is_fetched_and_refs_are_never_stale` | `tests/git_cache.rs` | AC3 (stale cache) and "ls-refs always go to GitHub". After a push, `ls-remote` through the cache lists the new head. The depth-1 fetch of it checks out the new tree (`notes.txt` = `two`) through one refresh. | End to end. |
| `a_token_github_refuses_is_refused_as_github_answers_and_nothing_comes_from_the_mirror` | `tests/git_cache.rs` | AC3 (an upstream 401 is relayed and nothing is served). Both mirrors are filled. One direct v2 upload-pack POST through the proxy (reqwest, CONNECT, the cache's CA) acts as a **positive control**: a valid token gets 200 with a `packfile` and GitHub is not asked. Then:<br>- a revoked token gets **401**, with no `packfile`;<br>- `READER`, already accepted for `acme/widgets`, asks for `acme/secret` and gets **404**, with no `packfile`. That catches an auth cache keyed by the header alone. | End to end. The POST is sent directly, because `git` always calls `info/refs` first, which would hide a serve path that skips the check. |
| `a_fetch_without_depth_1_is_passed_through_to_github` | `tests/git_cache.rs` | AC3 (a request without `deepen 1` is passed through). The mirror is checked to hold the commit first. A full fetch then reaches GitHub as an upload-pack body with no `deepen`, and the client gets the whole history (not shallow, with the first commit). | End to end. |
| `concurrent_fetches_of_one_missing_commit_share_one_refresh` | `tests/git_cache.rs` | AC4. GitHub holds the commit's fetches for 2 s, and 6 jobs fetch the missing commit at once. All six get the right tree, the cache's git log shows **exactly one** refresh, and fewer than 6 fetches for the SHA reach GitHub, which rules out passing every job through. | End to end. |
| `no_token_reaches_a_log_line_a_childs_arguments_or_a_file` | `tests/git_cache.rs` | AC6. Every tracing event at TRACE is captured. The test runs a refresh, a served fetch, a 401 and a pass-through. Then neither the raw token nor its base64 credential may appear in:<br>- any git argv the cache ran, which includes the refresh command;<br>- any file under `root`;<br>- the log.<br>A recorded refresh is required, so the argv check is never vacuous. | End to end. The secrets only exist along those paths. |
| `owner_and_repository_names_outside_githubs_character_set_are_refused` | `tests/git_cache.rs` | AC5. Accepted: `acme/widgets`, `Performant-Labs/aftersight`, `octo-org/.github`, `o1/my_repo.v2`, each mapped to `root/mirrors/github.com/<owner>/<repo>.git`. Refused (`None`): empty names, `.`, `..`, `wid..gets`, `../widgets`, `/`, `\`, space, `%2F`, `%2e%2e`, non-ASCII, LF, NUL, in the owner or the repo. | Unit, on a pure function. |

**The stand-in GitHub** (in `tests/git_cache.rs`):
- `git http-backend` as CGI behind hyper and tokio-rustls, with a certificate from an rcgen CA. The cache is given that CA through `with_upstream`.
- Per-repository token checks: 401 with `WWW-Authenticate` for an unknown token, 404 for no access.
- It records every request.
- It accepts both `/owner/repo` and `/owner/repo.git`.

**New dev-dependencies** in `crates/gridops-host-agent/Cargo.toml`: hyper (http1, server), hyper-util (tokio), http-body-util, tokio-rustls (aws_lc_rs, tls12) and rcgen 0.14.9 (aws_lc_rs, crypto, pem).
- They are declared directly, not as `workspace = true`. F may move them into `[workspace.dependencies]` when F adds the production ones (A warn 5).
- rcgen is **0.14.9 on purpose**. 0.14.10 and later need aws-lc-rs ≥ 1.18, which would raise the locked aws-lc-rs 1.17.3, the crypto that reqwest ships with, from a test change. `Cargo.lock` only gains packages (rcgen, x509-parser and its parsers, yasna); no existing version moves.

**Deliberately not tested** (left for review by S and the diff gate):
- The `main.rs` wiring: started only in `serve`, not in helper mode (A warn 1).
- "Configured only when the listener is up" (the liveness flag).
- The 5-minute positive-check TTL.
- Hourly maintenance and LRU eviction (`GRIDOPS_AGENT_GIT_CACHE_MAX_GB`).
- The docs and the CHANGELOG (AC8).
- A filter or `deepen-since` request passing through. `deepen 1` stands for the whole class of requests that must pass through.

None of these is an AC with a test requirement, and each needs either a fleet session or time control.

## RED confirmation
All runs went through the run's build env and process guard. The toolchain is rustc 1.98.1 (CI's).

**1. Compile RED in the worktree (the real state): only the contract items are missing.**
```
cargo test -p gridops-host-agent --no-fail-fast
error[E0432]: unresolved import `gridops_host_agent::git_cache`        --> tests/docker_runtime.rs:21:5
error[E0599]: no method named `with_git_cache` found for struct `DockerRuntime`  --> tests/docker_runtime.rs:418:40
error[E0433]: cannot find `git_cache` in `gridops_host_agent`           --> tests/docker_gitlab.rs:567:37, :567:74
error[E0599]: no method named `with_git_cache` found for struct `DockerRuntime`  --> tests/docker_gitlab.rs:576:30
error[E0432]: unresolved import `gridops_host_agent::git_cache`        --> tests/git_cache.rs:36:5
cargo test -p gridops-host-agent --lib --bins --test dispatch --test version
  lib 30 passed; main 0; dispatch 8 passed; version 1 passed     (untouched suites stay green)
cargo fmt -p gridops-host-agent --check                         -> clean
```

**2. Runtime RED behind the compile RED.** This used throwaway stubs in a scratch copy of the tree (`/tmp`). They were never in the worktree and never staged. `mirror_path` was always the naive unvalidated join.

**Stub v1: today's behaviour under the new names.** The listener accepts and drops, `runner_args` is empty, and `with_git_cache` is a no-op.
```
a_github_runner_gets_the_git_cache_…_only_the_ca_certificate   Error: the runner must get the CA certificate, read-only, and nothing else: []
owner_and_repository_names_outside_githubs_character_set_are_refused   Error: ""/"widgets" was not refused
(all 6 end-to-end tests)                                       Error: the cache gives a runner no environment: []
docker_gitlab 11 passed (guard), the AC1 guard passed
```

**Stub v3: a pass-through-only MITM proxy.** It handles CONNECT for `github.com:443` only, terminates TLS with an rcgen `github.com` leaf from its own CA (`ca.pem` 0644, key 0600), and forwards every request to the upstream with reqwest. It has no mirror, no refresh and no auth check. `runner_args` is the brief's, and `with_git_cache` adds them in `start` after `create_args`. This is the strongest check that each end-to-end test reaches its own feature assertion: the client configuration, the CONNECT, the cache CA through the mount mapping and the token header all work, and the tests still fail where the cache is missing.
```
a_shallow_fetch_is_served_from_the_mirror_and_its_repeat_never_reaches_github     Error: expected one refresh of ef3d969e…, got []
a_commit_pushed_after_the_mirror_was_filled_is_fetched_and_refs_are_never_stale   Error: expected one refresh of the new commit, got []
a_token_github_refuses_is_refused_as_github_answers_and_nothing_comes_from_the_mirror   Error: a fetch the mirror can serve reached GitHub
a_fetch_without_depth_1_is_passed_through_to_github                               Error: the depth-1 fetch did not put the commit in the mirror
concurrent_fetches_of_one_missing_commit_share_one_refresh                        Error: 6 concurrent fetches caused 0 refreshes: []
no_token_reaches_a_log_line_a_childs_arguments_or_a_file                          Error: no refresh was recorded, so there is no refresh command to check
owner_and_repository_names_outside_githubs_character_set_are_refused              Error: ""/"widgets" was not refused
a_github_runner_gets_the_git_cache_…_only_the_ca_certificate                      ok   (stub v3 wires the seam as the brief says)
a_gitlab_runner_never_gets_the_git_cache                                          ok   (guard)
```
- **Mutation, with stub v3 mounting the CA by `-v <ca>:/etc/gridops-git-cache/ca.pem:ro`:** the AC2 test fails with `the runner must get the CA certificate, read-only, and nothing else: ["-v …/git-cache/ca.pem:/etc/gridops-git-cache/ca.pem:ro"]`.
- **The fixture itself was checked with a scratch probe, without the cache.** Real `git` straight to the stand-in GitHub, with its CA:
  - `ADMIN` and `READER` on widgets: exit 0;
  - `READER` on secret: `repository … not found`, the 404;
  - `REVOKED`: `could not read Username`, the 401.
  - reqwest with `tls_certs_only` gets 200 on `info/refs`.
  - An OID-only depth-1 fetch makes no `ls-refs` call. Counting only `command=fetch` upload-pack calls in the "no upstream call" assertions is therefore exact.
- **Lint:** `cargo clippy -p gridops-host-agent --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` (CI's command) is clean on all three test files against the stub. Only the stub's own lints were silenced.

## Notes for F
- `runner_environment` in `tests/git_cache.rs` builds the client's environment from your `runner_args()`. The `sslCAInfo` value `/etc/gridops-git-cache/ca.pem` is mapped back to the `--mount` source, so the pairs must be adjacent flag/value tokens.
- The direct-POST test sends a pkt-line body: `command=fetch`, `agent=`, `object-format=sha1`, then the delimiter, `thin-pack`, `no-progress`, `ofs-delta`, `deepen 1`, `want <sha>`, `done`, flush. The command and capability lines have no LF; the argument lines end in LF. Your parser must take both forms, as git's does.
- GitHub in the test answers 401 with `WWW-Authenticate` and 404 for no access. The test expects your answer to carry the same status.
- The rerun clears the caller's proxy variables, so your reqwest client is not routed elsewhere in tests. In production, decide deliberately whether the upstream client honours `HTTPS_PROXY`.
- A failing end-to-end test prints the rerun's stdout and stderr and every git command the cache ran.

## Ready for F
RED is valid. Each new test fails before the feature for the right reason:
- in the worktree, on the missing contract items;
- behind that, on its own feature assertion, both against today's behaviour (stub v1) and against a pass-through-only proxy (stub v3).

The extended AC1 test and the GitLab test are guards: they are green once the code compiles, by design. F may implement against these tests.
