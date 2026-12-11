# [#298](https://github.com/Performant-Labs/gridops/issues/298) Shared host package cache (npm, Cargo)

- Title (Conventional Commit): feat(host-agent): share an npm and Cargo cache between runners on a machine
- Closes (PR body): #298
- Rigor: in-session

The issue body follows, verbatim; it is the spec.

## Problem

On a machine with a slow uplink, every GridOps Docker runner downloads its package dependencies again, because each runner is a fresh container with an empty npm cache and an empty Cargo registry. On the lossy host (lossy ~2 MB/s wireless uplink) job setup takes 30–45 minutes; the target is 5–10.

- Performant-Labs/aftersight's CI runs `npm ci` in every job and deliberately turns off `actions/setup-node`'s `cache: npm` (aftersight #1532/#1595). The repository uses no GitHub Actions caches at all.
- Jobs that build Rust download the crates.io registry index and every crate in every job.

Companion of #297 (the Git cache for checkouts). Same model: opt-in per machine, host-only, no workflow change.

## Design

A shared, host-local **package cache**, opt-in per machine with the agent setting `GRIDOPS_AGENT_PACKAGE_CACHE=on` (unset or anything else: off, and runner containers are created exactly as today).

When it is on, every **GitHub** runner container the agent creates (not GitLab runners, not native runners) gets:

- A read-write bind mount of `<state dir>/package-cache` at `/gridops-cache` (the agent creates `npm/` and `cargo/` under it, mode 0755, before the first runner uses it).
- Environment, which the runner passes to job steps:
  - `npm_config_cache=/gridops-cache/npm`: npm's cache (cacache) is content-addressed, written atomically, and checked against the lockfile's `integrity` on every read, so concurrent jobs can share it and a damaged entry is refetched, never used. A job that passes its own `--cache` still uses its own.
  - `CARGO_HOME=/gridops-cache/cargo`: the registry index, crate files, extracted sources and git checkouts are shared, **and so are Cargo's own lock files** (`.package-cache`, `.package-cache-mutate`, `.global-cache`), which live in `CARGO_HOME`'s root. Cargo takes those locks with `flock`, which holds across containers on one host file system, so concurrent jobs serialize their downloads and extraction exactly as two cargo processes on one machine do. Mounting only `registry/` and `git/` would leave each container its own lock and let two jobs extract the same crate at once; that is why the whole `CARGO_HOME` moves. The image's toolchain is unaffected: `cargo`, `rustc` and `rustup` stay on `PATH` from the image (`/usr/local/cargo/bin` in pl-runner) and the toolchains stay in `RUSTUP_HOME`.
  - `GRIDOPS_HOST_CACHE=on`: a signal a workflow can read (through a step that copies it into `$GITHUB_ENV`) to skip uploading its own dependency cache to GitHub on such machines.
- No target directory and no sccache are shared: a build directory written by two jobs at once is not safe, and the downloads are the cost on a slow uplink, not the compile.

### Trust and cleanup

- The cache is writable by every job on the machine, so a job could plant content another job then uses. npm verifies integrity on read; Cargo trusts an extracted source directory that is marked complete. Turn it on only for machines whose jobs are all trusted to the same degree, which holds on any machine whose profiles share the host Docker socket (such jobs can already reach the whole host). The docs say so plainly.
- Disk: when `<state dir>/package-cache` is over `GRIDOPS_AGENT_PACKAGE_CACHE_MAX_GB` (default 30), the agent empties it, but only at a moment when it runs no runner container, so no job loses files mid-use. It checks hourly. It is refilled on demand.
- Turning the setting off stops new runners from getting the mount; the directory stays until removed by hand (documented).

## Work

- `crates/gridops-host-agent/src/docker.rs`: the mount and the three variables for GitHub runner containers when the cache is on. Keep the change at the point where the start assembles its environment and volume arguments (`DockerRuntime::start`, around `env.push("RUNNER_ALLOW_RUNASROOT=1")`) small and self-contained: #297 changes the same function in parallel, and the two must merge cleanly.
- A small module for the setting, the directories and the hourly size check (for example `crates/gridops-host-agent/src/package_cache.rs`).
- `crates/gridops-host-agent/src/main.rs`: read the setting, prepare the directories, start the hourly check.
- `docs/fleet-agent.md`: a "Package cache" section (what is shared, the setting, a systemd drop-in to turn it on, concurrency, trust, disk and cleanup, the `GRIDOPS_HOST_CACHE` signal with an example step) and rows in the settings table.

## Acceptance criteria

1. Setting unset: `docker create` arguments are exactly as before (test).
2. Setting on: a GitHub runner container gets the `/gridops-cache` mount and `npm_config_cache`, `CARGO_HOME` and `GRIDOPS_HOST_CACHE` (test); a GitLab runner does not (test).
3. The directories are created when missing, and a missing or unwritable state directory fails the start with a configuration error rather than starting a runner without its cache (test).
4. The size check empties the cache only when over the limit and no runner container of the agent is running (test with a fake listing).
5. Real concurrency check: two `cargo fetch` processes with the same `CARGO_HOME` on a test project run at once and both succeed (test, or a documented manual check if network is not available in CI).
6. `cargo clippy --workspace --all-targets -- -D warnings` and the workspace tests pass.
7. `docs/fleet-agent.md` documents the feature, the trust caveat, and the setting.

Rollout (with #297, approved by the operator): deploy the agent to the lossy host, set `GRIDOPS_AGENT_PACKAGE_CACHE=on`, measure a cold and a warm aftersight `npm ci` on the lossy host.

## Notes for the implementor

- #297 (Git cache) is implemented in parallel on branch feat/297-git-cache and edits the same `DockerRuntime::start` in `docker.rs`, `main.rs` and `docs/fleet-agent.md`. Add your code as separate functions and separate doc sections, touching those shared spots with as few lines as possible.
- pl-runner image facts: runs as root, HOME=/root, CARGO_HOME=/usr/local/cargo (its bin on PATH), RUSTUP_HOME=/usr/local/rustup, npm cache default /root/.npm, git 2.43.
- The workspace lints forbid unwrap/expect/panic and unsafe; clippy pedantic is on.
