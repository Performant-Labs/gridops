# [#299](https://github.com/Performant-Labs/gridops/issues/299) Verified runner cache (action archives, tool cache) and the verify/prune pass

- Title (Conventional Commit): feat(host-agent): cache action archives and tools on the machine, verified by hash
- Closes (PR body): #299
- Rigor: in-session

The issue body follows, verbatim; it is the spec. It was amended after architecture review rounds 1 and 2: round 1's two blocks (total cap, last-use signal) and round 2's block (lifecycle of per-runner tool folders) are resolved as the reviewer suggested, and the warn findings are adopted.

## Problem

Third slice of making a slow-uplink machine (Io: lossy, about 2 MB/s) usable for CI, after #297 (Git cache) and #298 (npm and Cargo package cache). Each GitHub runner container still downloads, in every job:

- **Every action it uses.** aftersight's CI uses `actions/checkout@v5` and `actions/setup-node@v5` in 13 jobs each, plus `actions/upload-artifact@v7`. The runner fetches each action's tarball from GitHub per job.
- **Tool versions.** `actions/setup-node` downloads the requested Node release (about 30 MB) into the runner's tool cache, which is empty in a fresh container.

The operator's rule for every cache: **every cached item is integrity-checked by hash, and a mismatch refreshes it instead of breaking the job. A job never runs on unverified content.**

## Design

All of it is opt-in with one agent setting, `GRIDOPS_AGENT_RUNNER_CACHE=on`. Unset: runner containers are created exactly as today. It applies to GitHub runner containers only (not GitLab, not native). Everything lives under `<state dir>/runner-cache/`.

### 1. Action archives (`ACTIONS_RUNNER_ACTION_ARCHIVE_CACHE`)

- The runner reads `<dir>/<owner>_<repo>/<sha>.tar.gz` from the directory named by `ACTIONS_RUNNER_ACTION_ARCHIVE_CACHE` instead of downloading that action at that commit. The agent mounts `<state dir>/runner-cache/actions` **read-only** at `/gridops-runner-cache/actions` and sets the variable. Jobs cannot write to it.
- **What gets cached:** when the agent cleans up a runner, it reads the actions that runner downloaded from the runner's worker log (`_diag/Worker_*.log` lines `Download action repository '<owner>/<repo>@<ref>' (SHA:<sha>)`, read with `docker cp` or `docker exec` before the container is removed). Each `<owner>/<repo>@<sha>` not yet cached is queued.
- **How it is built, so its content is verified by construction:** the agent fetches exactly that commit with git (`git fetch --depth=1 https://github.com/<owner>/<repo>.git <sha>` into a scratch bare repository, anonymously; public actions only, a private one is skipped and logged). Git checks every object against its hash and the commit against `<sha>`. The agent then writes `git archive --format=tar.gz --prefix=<owner>-<repo>-<sha>/ <sha>`, the layout GitHub's tarball has, to a temporary file, records its SHA-256 in `<sha>.tar.gz.sha256`, and renames both into place. A fetch or archive failure leaves nothing behind.
- **Verify on use:** before it creates each runner container, the agent checks the SHA-256 of every archive against its `.sha256` file. A mismatched, unreadable or unrecorded archive is deleted and requeued, so the runner then downloads that action from GitHub itself. Check a size-and-mtime fast path only if the full check is measured to cost more than 1 second per start on Io; otherwise always hash fully. Log every eviction at info.

### 2. Tool cache (`RUNNER_TOOL_CACHE`)

- A **verified store** of completed tool directories: `<state dir>/runner-cache/tools/store/<tool>/<version>/<arch>/`, each with a manifest `<arch>.sha256` listing the SHA-256 of every file and symlink target (sorted relative paths, file mode included) and a hash of that list.
- **Per runner:** a writable directory `<state dir>/runner-cache/tools/runners/<environment id>` (mode 0777, because it belongs to that one runner and the job may run as a non-root user), mounted into the container and named by `RUNNER_TOOL_CACHE` and `AGENT_TOOLSDIRECTORY`. **In Prepare** (which has the time budget; Start has 30 s), the agent copies each store entry into it **while hashing every file**, and keeps only entries whose hashes match their manifest. A mismatched entry is evicted from the store and not copied. After a good copy it writes the `<arch>.complete` marker that `@actions/tool-cache` checks. Start only mounts the folder. If the folder is missing at Start, the runner gets an empty one; Start never fails over it. Profiles that share the Docker socket already keep their tool cache in `<work folder>/_tool` (`shared_socket_args`). For them, Start renames the prepared folder to `<work folder>/_tool` right after the work folder is created (one rename on the same file system) and adds no second pair of variables.
- **Harvest:** at runner cleanup, each `<tool>/<version>/<arch>` in the runner's tool cache that has its `.complete` marker and is not in the store is hashed into a manifest and moved into the store (staged, then renamed). Then the runner's directory is removed.
- No directory is shared writable between running jobs, so there are no concurrent-write problems.
- **Per-runner folders are transient and belong to their runner:**
  - **Cleanup** finds the folder through the same `docker inspect` that gives the image: `parse_shared_folders_leftover` also recognises a direct child of `<runner-cache>/tools/runners/` (the root is passed in; it depends on the state dir and is not a core constant). Harvest runs first, then `remove_shared_folders` removes it.
  - **Every Start failure path** removes it, together with the other `folders`.
  - **The hourly pass** removes a per-runner folder that is older than one hour and whose environment has no container of the agent (the container listing lives in `docker.rs`, like `check_package_cache` on #298). It tries `remove_tree` first, because a folder no job ever mounted holds only agent-owned copies, and falls back to `remove_shared_folder` with the last runner image, as #298 does.

### 3. Verify and prune pass (hourly, in the agent), for this slice's caches only

- Re-hash every action archive and every tool-store entry; evict mismatches and entries with no manifest.
- **Last use, recorded from real use:**
  - **Action archives:** at cleanup, the agent touches `<sha>.tar.gz.used` for each action the runner's worker log names (the same lines it reads to queue new archives). Confirm against actions/runner's `ActionManager` that the line is logged when the archive cache serves the action too; if it is not, use the mtime of the queue entry instead and say so in the docs. An archive not used for 14 days is evicted.
  - **Tools:** there is no reliable signal that a job read a tool, so a tool-store entry **expires 30 days after it was harvested** (its manifest's mtime). A job that still needs that version downloads it, and harvest stores it again, verified. Document this.
- **Disk cap for this slice only:** `GRIDOPS_AGENT_RUNNER_CACHE_MAX_GB` (default 10). It measures only what it can evict, `runner-cache/actions/` and `runner-cache/tools/store/`; per-runner folders and staging are not counted and never cause an eviction. Over the cap: action archives least recently used first, then tool entries oldest harvest first, until under 90% of the cap. #297's Git mirrors and #298's package cache keep their own caps (`GRIDOPS_AGENT_GIT_CACHE_MAX_GB`, `GRIDOPS_AGENT_PACKAGE_CACHE_MAX_GB`), and this slice never deletes in their folders. The docs give the machine's worst case: the three caps plus one tool-store copy per running runner.
- Every eviction is logged at info with the entry, the reason (`hash-mismatch`, `no-manifest`, `unused`, `expired`, `over-cap`) and the bytes freed, plus one summary line per pass.

The integrity pass for #298's package cache (npm `cache verify`, Cargo `.crate` checksums) is a follow-up issue in #298's own `package_cache` module after #298 merges, under that module's lock. It is not in this slice.

### Not in this slice (and why)

- **Docker images:** pulled images already stay on the host, and the agent's prepare reuses them. A pull-through registry mirror adds a service and a second trust path for little gain on a host that keeps its images. Document only.
- **Pinned binaries a workflow downloads itself:** the seam is in each workflow (for example `NEXTEST_URL` in Holler's install script, which already checks a pinned SHA-256). Holler's Io jobs run on Holler's own native runners, not GridOps containers, so the agent cannot serve them. Document only.

### Engineering rules (from the architecture review)

- **Seam:** `#[must_use] DockerRuntime::with_runner_cache(self, cache) -> Self` in its own `impl` block, with a pure `runner_args(environment, shared)`; `DockerRuntime::new` is unchanged. Read-only mounts use `--mount type=bind,...,readonly`, never `-v`, and `actions/` is created before it is mounted.
- **Failures never fail a runner:** a cache error in Prepare, Start or Cleanup is logged and the runner proceeds without that cache. With a helper socket (`GRIDOPS_AGENT_HELPER_SOCKET`), the cache is off and a warning is logged.
- **Cleanup order:** read the worker log with `docker cp` before `docker rm`, and harvest before `remove_shared_folders`. Archive builds run in a bounded background worker, never inside Cleanup.
- **Untrusted job output:** harvest walks with `symlink_metadata` and never follows a link. It records a link with its target string, refuses a whole entry with an absolute link or one that resolves outside it (reuse `link_out_of`), and refuses anything that is not a regular file, folder or link. Files written by root jobs are copied while hashed into an agent-owned staging folder, then renamed; root-owned folders are removed with `remove_shared_folder`. Owner and repository from the worker log are validated against GitHub's character set with no `..`, and the SHA must be exactly 40 hex characters, before any path or URL is built. The queue is bounded.
- **Locking:** one owned `tokio` Mutex for the runner cache (like `externals_lock`) covers verify, evict, the archive builder's renames and the tool store.
- **Docker calls** stay in `docker.rs` (`docker.rs` depends on `runner_cache`, never the reverse). Reuse `remove_tree`. Staging stays under `runner-cache/`.

## Work

- `crates/gridops-host-agent/src/runner_cache/mod.rs` (new) and `tests/runner_cache.rs`: settings, action-archive build and verify, tool store copy-with-verify and harvest, the hourly pass and the cap.
- `crates/gridops-host-agent/src/docker.rs`: the mounts and variables at start, the worker-log read and harvest at cleanup. #297 and #298 change the same start function in parallel. Keep this slice's code in separate functions and touch the shared spots in as few lines as possible.
- `crates/gridops-host-agent/src/main.rs`: read the setting, start the pass.
- `docs/fleet-agent.md`: a "Runner cache" section covering what is cached, the settings, the integrity rule and how each kind is verified, the pass, last use and expiry, the cap and the three caps' sum, what is not cached and why, and settings-table rows. CHANGELOG entry.

## Acceptance criteria

1. Setting unset: `docker create` arguments are unchanged (test).
2. A corrupted action archive (one byte changed) is deleted before the next runner start and not mounted for it (test). One with no `.sha256` is treated the same way (test).
3. An archive built from a local test repository matches `git archive` of that commit, and its recorded SHA-256 matches (test with a local `file://` upstream).
4. A tool-store entry with one changed file is evicted and not copied into the runner's tool cache. A good entry is copied, and its `.complete` marker is written (test).
5. Harvest moves only entries with a `.complete` marker, and records a manifest that verifies (test).
6. The worker-log parser extracts `<owner>/<repo>` and the SHA from real runner log lines, including a local action that has no SHA, which is ignored (test with fixture lines).
7. Last use: an archive named in a cleaned-up runner's worker log has its `.used` refreshed, and one not named does not (test). A tool entry older than 30 days since harvest is evicted (test).
8. The cap evicts least recently used archives first, then the oldest-harvested tools, and never touches anything outside `runner-cache/` (test).
9. Harvest refuses an entry containing an absolute symlink, a link that leads outside it, or a FIFO, and never follows links (test). Worker-log owner, repository and SHA that fail validation are dropped (test).
10. A per-runner tool folder with no container of its environment and older than one hour is removed by the pass, and one in use is kept; per-runner folders do not count toward the cap (test). A Start failure removes the folder (test).
11. `cargo clippy --workspace --all-targets -- -D warnings` and the workspace tests pass. The docs are updated.

## Notes for the implementor

- #297 (branch feat/297-git-cache) and #298 (branch feat/298-package-cache) are implemented in parallel and edit the same `DockerRuntime::start` in `docker.rs`, `main.rs` and `docs/fleet-agent.md`. Keep this slice's code in its own module and functions, and touch the shared spots in as few lines as possible. #298's package cache lives at `<state dir>/package-cache` with `npm/` and `cargo/` (a whole CARGO_HOME) under it. #297's Git mirrors live at `<state dir>/git-cache/`.
- pl-runner image facts: runs as root, HOME=/root, CARGO_HOME=/usr/local/cargo, RUSTUP_HOME=/usr/local/rustup, git 2.43, node at /usr/bin/node. Find its runner directory (the image's working directory) and its default tool-cache path from the image, not from memory.
- `@actions/tool-cache` treats `<tool>/<version>/<arch>` as cached when the sibling file `<arch>.complete` exists. Check this against the action's source before relying on it.
- The workspace lints forbid unwrap/expect/panic and unsafe; clippy pedantic is on.
