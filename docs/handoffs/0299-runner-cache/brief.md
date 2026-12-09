# [#299](https://github.com/Performant-Labs/gridops/issues/299) Verified runner cache (action archives, tool cache) and the verify/prune pass

- Title (Conventional Commit): feat(host-agent): cache action archives and tools on the machine, verified by hash
- Closes (PR body): #299
- Rigor: in-session

The issue body follows, verbatim; it is the spec.

## Problem

Third slice of making a slow-uplink machine (Io: lossy, about 2 MB/s) usable for CI, after #297 (Git cache) and #298 (npm and Cargo package cache). Each GitHub runner container still downloads, in every job:

- **Every action it uses.** aftersight's CI uses `actions/checkout@v5` and `actions/setup-node@v5` in 13 jobs each, plus `actions/upload-artifact@v7`. The runner fetches each action's tarball from GitHub per job.
- **Tool versions.** `actions/setup-node` downloads the requested Node release (about 30 MB) into the runner's tool cache, which is empty in a fresh container.

The operator's rule for every cache: **every cached item is integrity-checked by hash, and a mismatch refreshes it instead of breaking the job. A job never runs on unverified content.** That also applies to #298's package cache, which this slice gives a verify pass.

## Design

All of it is opt-in with one agent setting, `GRIDOPS_AGENT_RUNNER_CACHE=on`. Unset: runner containers are created exactly as today. It applies to GitHub runner containers only (not GitLab, not native). Everything lives under `<state dir>/runner-cache/`.

### 1. Action archives (`ACTIONS_RUNNER_ACTION_ARCHIVE_CACHE`)

- The runner reads `<dir>/<owner>_<repo>/<sha>.tar.gz` from the directory named by `ACTIONS_RUNNER_ACTION_ARCHIVE_CACHE` instead of downloading that action at that commit. The agent mounts `<state dir>/runner-cache/actions` **read-only** at `/gridops-runner-cache/actions` and sets the variable. Jobs cannot write to it.
- **What gets cached:** when the agent cleans up a runner, it reads the actions that runner downloaded from the runner's worker log (`_diag/Worker_*.log` lines `Download action repository '<owner>/<repo>@<ref>' (SHA:<sha>)`, read with `docker cp` or `docker exec` before the container is removed). Each `<owner>/<repo>@<sha>` not yet cached is queued.
- **How it is built, so its content is verified by construction:** the agent fetches exactly that commit with git (`git fetch --depth=1 https://github.com/<owner>/<repo>.git <sha>` into a scratch bare repository, anonymously; public actions only, a private one is skipped and logged). Git checks every object against its hash and the commit against `<sha>`. The agent then writes `git archive --format=tar.gz --prefix=<owner>-<repo>-<sha>/ <sha>`, the layout GitHub's tarball has, to a temporary file, records its SHA-256 in `<sha>.tar.gz.sha256`, and renames both into place. A fetch or archive failure leaves nothing behind.
- **Verify on use:** before it creates each runner container, the agent checks the SHA-256 of every archive against its `.sha256` file. A mismatched, unreadable or unrecorded archive is deleted and requeued, so the runner then downloads that action from GitHub itself. Check a size-and-mtime fast path only if the full check is measured to cost more than 1 second per start on Io; otherwise always hash fully. Log every eviction at info.

### 2. Tool cache (`RUNNER_TOOL_CACHE`)

- A **verified store** of completed tool directories: `<state dir>/runner-cache/tools/store/<tool>/<version>/<arch>/`, each with a manifest `<arch>.sha256` listing the SHA-256 of every file and symlink target (sorted relative paths, file mode included) and a hash of that list.
- **Per runner:** a writable directory `<state dir>/runner-cache/tools/runners/<environment id>`, mounted into the container and named by `RUNNER_TOOL_CACHE` (and `AGENT_TOOLSDIRECTORY`). At start the agent copies each store entry into it **while hashing every file**, and keeps only entries whose hashes match their manifest. A mismatched entry is evicted from the store and not copied. It writes the `<arch>.complete` marker that `@actions/tool-cache` checks after a successful copy. Profiles that share the Docker socket already keep their tool cache in `<work folder>/_tool` (see the existing "Docker actions and container jobs" section); use that same directory for them and copy into it.
- **Harvest:** at runner cleanup, each `<tool>/<version>/<arch>` in the runner's tool cache that has its `.complete` marker and is not in the store is hashed into a manifest and moved into the store (staged, then renamed). Then the runner's directory is removed.
- No directory is shared writable between running jobs, so there are no concurrent-write problems.

### 3. Verify and prune pass (hourly, in the agent)

- **Action archives and tool store:** re-hash everything and evict mismatches, entries with no manifest, and entries unused for 14 days. Track last use by touching a `.used` file at each start that uses the entry.
- **#298's package cache** (`<state dir>/package-cache`; follow #298's directory layout):
  - **npm:** run `npm cache verify --cache <dir>/npm` in a short-lived container of the runner image, with the cache mounted. cacache re-hashes its content, drops corrupt entries and garbage-collects; npm refetches a missing entry on the next `npm ci`, which checks lockfile integrity.
  - **Cargo:** check each `registry/cache/<index>/<name>-<version>.crate` against the checksum Cargo recorded for that version in its index cache under `registry/index/<index>/.cache/`. On a mismatch delete the `.crate` and its extracted `registry/src/<index>/<name>-<version>/` directory, so Cargo downloads and verifies it again. An extracted source directory whose `.crate` was evicted is deleted too.
  - Both run only while no runner container of the agent is running, so no job sees files disappear mid-use. A pass that cannot find such a moment within the hour skips and says so.
- **Disk cap for all caches together** (Git mirrors from #297, package cache from #298, this slice): `GRIDOPS_AGENT_CACHE_MAX_GB`, default 40. Over the cap, the least recently used entries are evicted until the total is under 90% of it.
- Every eviction is logged at info with the entry, the reason (`hash-mismatch`, `no-manifest`, `unused`, `over-cap`) and the bytes freed. One summary line per pass.

### Not in this slice (and why)

- **Docker images:** pulled images already stay on the host, and the agent's prepare reuses them. A pull-through registry mirror adds a service and a second trust path for little gain on a host that keeps its images. Document only.
- **Pinned binaries a workflow downloads itself:** the seam is in each workflow (for example `NEXTEST_URL` in Holler's install script, which already checks a pinned SHA-256). Holler's Io jobs run on Holler's own native runners, not GridOps containers, so the agent cannot serve them. Document only.

## Work

- `crates/gridops-host-agent/src/runner_cache/` (new): settings, action-archive build and verify, tool store copy-with-verify and harvest, the hourly pass, the disk cap, and the Cargo checksum check.
- `crates/gridops-host-agent/src/docker.rs`: the mounts and variables at start, the worker-log read and harvest at cleanup. #297 and #298 change the same start function in parallel. Keep this slice's code in separate functions and touch the shared spots in as few lines as possible.
- `crates/gridops-host-agent/src/main.rs`: read the setting, start the pass.
- `docs/fleet-agent.md`: a "Runner cache" section covering what is cached, the setting, the integrity rule and how each kind is verified, the pass, the cap, what is not cached and why, and settings-table rows.

## Acceptance criteria

1. Setting unset: `docker create` arguments are unchanged (test).
2. A corrupted action archive (one byte changed) is deleted before the next runner start and not mounted for it (test). One with no `.sha256` is treated the same way (test).
3. An archive built from a local test repository matches `git archive` of that commit, and its recorded SHA-256 matches (test with a local `file://` upstream).
4. A tool-store entry with one changed file is evicted and not copied into the runner's tool cache. A good entry is copied, and its `.complete` marker is written (test).
5. Harvest moves only entries with a `.complete` marker, and records a manifest that verifies (test).
6. The worker-log parser extracts `<owner>/<repo>` and the SHA from real runner log lines, including a local action that has no SHA, which is ignored (test with fixture lines).
7. The Cargo check deletes a `.crate` whose SHA-256 differs from the index checksum, together with its `src` directory, and keeps a good one (test with a fixture index cache entry).
8. The pass does not touch the package cache while a runner is running (test with a fake listing).
9. The disk cap evicts least recently used entries first (test).
10. `cargo clippy --workspace --all-targets -- -D warnings` and the workspace tests pass. The docs are updated.

## Notes for the implementor

- #297 (branch feat/297-git-cache) and #298 (branch feat/298-package-cache) are implemented in parallel and edit the same `DockerRuntime::start` in `docker.rs`, `main.rs` and `docs/fleet-agent.md`. Keep this slice's code in its own module and functions, and touch the shared spots in as few lines as possible. #298's package cache lives at `<state dir>/package-cache` with `npm/` and `cargo/` (a whole CARGO_HOME) under it. #297's Git mirrors live at `<state dir>/git-cache/`.
- pl-runner image facts: runs as root, HOME=/root, CARGO_HOME=/usr/local/cargo, RUSTUP_HOME=/usr/local/rustup, git 2.43, node at /usr/bin/node. Find its runner directory (the image's working directory) and its default tool-cache path from the image, not from memory.
- `@actions/tool-cache` treats `<tool>/<version>/<arch>` as cached when the sibling file `<arch>.complete` exists. Check this against the action's source before relying on it.
- The workspace lints forbid unwrap/expect/panic and unsafe; clippy pedantic is on.
