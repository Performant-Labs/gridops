# [#297](https://github.com/Performant-Labs/gridops/issues/297) Per-machine Git cache for ephemeral runners

- Title (Conventional Commit): feat(host-agent): add a per-machine Git cache that runners use through a git-only proxy
- Closes (PR body): #297
- Rigor: in-session

The issue body follows, verbatim; it is the spec. Notes for the implementor are at the end.

## Problem

Ephemeral Docker runners download the whole checkout from GitHub for every job. On a machine with a slow uplink this stops CI.

Measured on the lossy host on 2026-12-09 at about 2:10 PM MST: 16 `linux-host-i` runners all sat in `actions/checkout` (`git fetch --no-tags --depth=1 origin <sha>` for the private Performant-Labs/aftersight repo, about 270 MB) for 15+ minutes and timed out. The lossy host's uplink was saturated: 160 ms RTT to 1.1.1.1 against 1.8 ms to the LAN gateway, about 57 KB/s from GitHub, about 4 Mbit/s in total. As a stopgap `linux-host-i` is capped at 4 runners (it was desired 15 / max 15).

## Design

A Git cache in `gridops-host-agent`, opt-in per machine, that runners use with **no workflow change**. `actions/checkout@v4`/`v5` keeps working unmodified.

### How runners reach it: a git-only HTTPS proxy

- The agent listens on an address the runners can reach (setting `GRIDOPS_AGENT_GIT_CACHE_LISTEN`, for example `172.17.0.1:7878`, the docker0 gateway on the lossy host). Unset means the cache is off and nothing changes.
- Each GitHub runner container it starts gets git's command-scope configuration through the environment (`GIT_CONFIG_COUNT` / `GIT_CONFIG_KEY_n` / `GIT_CONFIG_VALUE_n`, git 2.31+; the pl-runner image has git 2.43). The runner passes its environment to job steps, so `actions/checkout`'s git sees it:
  - `http.https://github.com/.proxy = http://<listen address>`
  - `http.https://github.com/.sslCAInfo = /etc/gridops-git-cache/ca.pem`
- Both keys are scoped to `https://github.com/` URLs and only change git. curl, the GitHub API (`api.github.com`), release downloads and LFS object storage are untouched.
- The proxy accepts only `CONNECT github.com:443` and refuses any other target. It terminates TLS with a `github.com` certificate signed by a per-machine CA the agent creates in its state directory. The CA key stays there (mode 0600, agent user only); only the CA **certificate** is bind-mounted read-only into runner containers.
- `actions/checkout` sets `http.https://github.com/.extraheader` with the job's token, so the job's own `Authorization` header reaches the proxy inside TLS. **The cache authenticates to GitHub with that header, the same credential the runner's job uses.** The agent stores no GitHub credential. A header is held only in memory for the request, is passed to a child `git fetch` through that child's environment (never its arguments or a file), and is never logged.

### What the cache serves, and when it falls back to GitHub

- `GET .../info/refs` and protocol v2 `ls-refs` always go to GitHub, so refs are never stale.
- A protocol v2 `fetch` with `deepen 1` (actions/checkout's default `fetch-depth: 1`), no `filter`, no `deepen-since`/`deepen-not`/`deepen-relative`/`want-ref`, is served from the machine's mirror of that repository, once every wanted object is there.
- Before it serves anything from a mirror, the proxy checks the request's own `Authorization` with GitHub (`GET info/refs?service=git-upload-pack`, protocol v2: a few hundred bytes). A 401/403/404 is relayed as is. A positive check is remembered for 5 minutes, keyed by a SHA-256 of the header and the repository. So a job can never read a repository from the cache that its token cannot read on GitHub, and nothing crosses between repositories or jobs.
- A want missing from the mirror: the request waits for a refresh of that repository (one at a time per repository: concurrent jobs wait for the refresh in flight and then find the objects; no stampede). The refresh is `git fetch --depth=1 --no-tags https://github.com/<owner>/<repo>.git +<sha>:refs/gridops/want/<sha>` for the missing SHAs, with the requesting job's header. Measured on cli/cli: the first fetch of a commit is a 16 MB depth-1 snapshot; a commit five commits newer then adds 236 KB, because git negotiates against what the mirror has.
- Anything else, or a want still missing after the refresh, or a failed refresh, is passed through to GitHub unchanged. A stale or empty cache gives the same result as no cache.
- Everything not a git upload-pack call (LFS batch API, `git-receive-pack`, anything else on github.com) is passed through to GitHub unchanged.

### The mirrors

- One bare, shallow mirror per repository: `<state dir>/git-cache/mirrors/github.com/<owner>/<repo>.git`, with `gc.auto=0` and `uploadpack.allowAnySHA1InWant=true`. Owner and repository names are validated (GitHub's character set, no `..`), so a request cannot name a path outside the cache.
- Serving runs the mirror's own `git upload-pack --stateless-rpc` (`GIT_PROTOCOL=version=2`).
- Mirrors are **not** mounted into containers. Runners get the objects over the proxy into their own checkout, so the checkout is self-contained (no alternates): Docker actions and `container:` jobs that read the workspace with git keep working.
- Light periodic maintenance (hourly): it drops `refs/gridops/want/*` not served for 7 days, then runs `git gc --prune=now` under that repository's exclusive lock (no serve or refresh runs meanwhile). When the cache is over its size limit (`GRIDOPS_AGENT_GIT_CACHE_MAX_GB`, default 20) it removes the least recently used mirrors whole; they fill again on demand. There is no credentialed periodic fetch: the agent holds no GitHub credential and must not keep job tokens after their request. Freshness comes from the per-request refresh instead.

### Failure behaviour

- The cache is only configured into a runner when the listener is up when the runner is created.
- If the proxy cannot reach GitHub, the client gets the upstream error, exactly as without the cache; `actions/checkout` retries its fetch three times.
- Agent restart: the listener comes back on the same address; a fetch in flight during the restart fails and is retried by `actions/checkout`.

### Alternatives considered

- `GIT_ALTERNATE_OBJECT_DIRECTORIES` / `objects/info/alternates` onto a read-only mounted mirror: the checkout then depends on objects outside it, so a Docker action or `container:` step that runs git on the workspace (without the variable or the mount) sees a corrupt repository. It also needs a credential on the agent to fill the mirror, and mounting every mirror into every runner lets a job read other repositories' objects.
- `url.<cache>.insteadOf https://github.com/`: git then sends `actions/checkout`'s `http.https://github.com/.extraheader` to nobody, because `http.<url>` settings match the rewritten URL; private repositories fail.
- A changed runner image (system gitconfig): ties the cache to one image and to every pool updating it; the environment works with any GitHub runner image with git 2.31+.

## Work

- `crates/gridops-host-agent/src/git_cache/` (new): CA and leaf certificate, CONNECT listener, request routing, protocol v2 request parsing, authorization check and its cache, mirror store with per-repository locking and refresh, upload-pack serving, maintenance.
- `crates/gridops-host-agent/src/docker.rs`: when the cache is on, GitHub runner containers get the `GIT_CONFIG_*` variables and the read-only CA certificate mount. GitLab runners and native runners are unchanged.
- `crates/gridops-host-agent/src/main.rs`: start the cache when `GRIDOPS_AGENT_GIT_CACHE_LISTEN` is set.
- `Cargo.toml` / `crates/gridops-host-agent/Cargo.toml`: hyper, hyper-util, http-body-util, rustls, tokio-rustls (all already in `Cargo.lock`) and rcgen.
- `docs/fleet-agent.md`: a "Git cache" section (what it does, the setting, how to turn it on with a systemd drop-in, what is cached and what passes through, security, disk use) and the settings table.

## Acceptance criteria

1. With the setting unset, runner containers are created exactly as before (test on the `docker create` arguments).
2. With it set, a GitHub runner container gets the four `GIT_CONFIG_*` values and a read-only mount of the CA certificate only; never the CA key and never a mirror (test).
3. An end-to-end test with real `git`: a local upstream served by `git http-backend` behind a test TLS endpoint; `git fetch --depth=1 origin <sha>` through the proxy (configured only through `GIT_CONFIG_*`, like a runner) returns the right tree; a second fetch of the same SHA performs no upload-pack call upstream; a new upstream commit is fetched correctly (stale cache); an upstream 401 is relayed and nothing is served from the mirror; a request without `deepen 1` is passed through.
4. Concurrent fetches of one missing SHA cause exactly one refresh (test).
5. Owner/repository names outside GitHub's character set, or with `..`, are refused (test).
6. No token appears in a log line, a child's arguments, or a file (test on the refresh command; review).
7. `cargo clippy --workspace --all-targets -- -D warnings` and the workspace tests pass.
8. `docs/fleet-agent.md` documents the feature and the setting.

Rollout (not part of the story, needs the operator's OK): deploy the agent build to the lossy host, set `GRIDOPS_AGENT_GIT_CACHE_LISTEN=172.17.0.1:7878` with a drop-in, then measure an aftersight checkout before and after and raise the `linux-host-i` cap.

## Notes for the implementor (from the design session)

- Prototype evidence (a dev host, git 2.53): a bare mirror with `uploadpack.allowAnySHA1InWant=true`, filled with `git fetch --depth=1 --no-tags <url> +<sha>:refs/gridops/want/<sha>`, serves `git -c protocol.version=2 fetch --no-tags --prune --depth=1 origin +<sha>:refs/remotes/origin/<branch>` (what actions/checkout runs) correctly; the checkout works and `git fsck` is clean.
- In zsh, write `${SHA}` not `$SHA:` in shell snippets (zsh's `:r` modifier eats the colon).
- Where runner containers are created: `crates/gridops-host-agent/src/docker.rs`, `DockerRuntime::start` (env assembled around the `env.push("RUNNER_ALLOW_RUNASROOT=1")` line; mounts added to `args`) and `create_args`. GitLab runners go through `start_gitlab` and must not get the cache. `DockerRuntime::new(network, socket)` is built in `main.rs`; the state dir comes from `state_dir()` in `main.rs` (systemd `StateDirectory=/var/lib/gridops-agent`, mode 0700; bind mounts from it work because the daemon mounts as root).
- Every dependency except rcgen is already in `Cargo.lock` (hyper 1.11, hyper-util 0.1.20, http-body-util 0.1.4, rustls 0.23, tokio-rustls 0.26). Use the crypto provider rustls already builds with in this workspace; do not add a second one if avoidable.
- The upstream base URL (`https://github.com`) and the trust roots for the upstream connection must be injectable for the end-to-end test (a local `git http-backend` upstream behind a test TLS endpoint, or plain HTTP for the upstream in tests only). The production default is GitHub with the system/webpki roots.
- The workspace lints forbid `unwrap`/`expect`/`panic` and `unsafe`; clippy pedantic is on.
