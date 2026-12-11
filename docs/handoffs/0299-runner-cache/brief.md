# [#299](https://github.com/Performant-Labs/gridops/issues/299) Verified runner cache (action archives, tool cache) and the verify/prune pass

- Title (Conventional Commit): feat(host-agent): cache action archives and tools on the machine, verified by hash
- Closes (PR body): #299
- Rigor: in-session

The issue body follows, verbatim; it is the spec. It was amended after architecture review rounds 1 and 2: round 1's two blocks (total cap, last-use signal) and round 2's block (lifecycle of per-runner tool folders) and round 3's block (the worker-log line) are resolved as the reviewer suggested. Every warn finding from rounds 2, 3 and 4 is folded into the text below (mostly under Engineering rules). Round 4 (run by hand on the operator's approval) PASSed.

## Problem

Third slice of making a slow-uplink machine (the lossy host: lossy, about 2 MB/s) usable for CI, after #297 (Git cache) and #298 (npm and Cargo package cache). Each GitHub runner container still downloads, in every job:

- **Every action it uses.** aftersight's CI uses `actions/checkout@v5` and `actions/setup-node@v5` in 13 jobs each, plus `actions/upload-artifact@v7`. The runner fetches each action's tarball from GitHub per job.
- **Tool versions.** `actions/setup-node` downloads the requested Node release (about 30 MB) into the runner's tool cache, which is empty in a fresh container.

The operator's rule for every cache: **every cached item is integrity-checked by hash, and a mismatch refreshes it instead of breaking the job. A job never runs on unverified content.**

## Design

All of it is opt-in with one agent setting, `GRIDOPS_AGENT_RUNNER_CACHE=on`. Unset: runner containers are created exactly as today. It applies to GitHub runner containers only (not GitLab, not native). Everything lives under `<state dir>/runner-cache/`.

### 1. Action archives (`ACTIONS_RUNNER_ACTION_ARCHIVE_CACHE`)

- The runner reads `<dir>/<owner>_<repo>/<sha>.tar.gz` from the directory named by `ACTIONS_RUNNER_ACTION_ARCHIVE_CACHE` instead of downloading that action at that commit. The agent mounts `<state dir>/runner-cache/actions` **read-only** at `/gridops-runner-cache/actions` and sets the variable. Jobs cannot write to it.
- **What gets cached:** when the agent cleans up a runner, it reads the actions that runner looked up from the runner's worker log: `_diag/Worker_*.log` lines `Check if action archive '<owner>/<repo>@<sha>' already exists in cache directory '<dir>'`, read with `docker cp` before the container is removed. The worker writes this Info trace on every archive-cache lookup, hit or miss, whenever `ACTIONS_RUNNER_ACTION_ARCHIVE_CACHE` names an existing folder (actions/runner `ActionManager.cs`; the `Download action repository` line goes only to the job log, which is deleted after upload, so it is not used). The line carries the resolved owner and repository, the name the cache path is built from, and it covers actions nested in composite actions. Each `<owner>/<repo>@<sha>` not yet cached is queued.
- **How it is built, so its content is verified by construction:** the agent fetches exactly that commit with git (`git fetch --depth=1 https://github.com/<owner>/<repo>.git <sha>` into a scratch bare repository, anonymously; public actions only, a private one is skipped and logged). Git checks every object against its hash and the commit against `<sha>`. The agent then writes `git archive --format=tar.gz --prefix=<owner>-<repo>-<sha>/ <sha>`, the layout GitHub's tarball has, to a temporary file, records its SHA-256 in `<sha>.tar.gz.sha256`, and renames both into place. A fetch or archive failure leaves nothing behind.
- **Verify on use:** before it creates each runner container, the agent checks the SHA-256 of every archive against its `.sha256` file. A mismatched, unreadable or unrecorded archive is deleted and requeued, so the runner then downloads that action from GitHub itself. Check a size-and-mtime fast path only if the full check is measured to cost more than 1 second per start on the lossy host; otherwise always hash fully. Log every eviction at info.

### 2. Tool cache (`RUNNER_TOOL_CACHE`)

- A **verified store** of completed tool directories: `<state dir>/runner-cache/tools/store/<tool>/<version>/<arch>/`, each with a manifest `<arch>.sha256` listing the SHA-256 of every file and symlink target (sorted relative paths, file mode included) and a hash of that list.
- **Per runner:** a writable directory `<state dir>/runner-cache/tools/runners/<environment id>` (mode 0777, because it belongs to that one runner and the job may run as a non-root user), mounted into the container and named by `RUNNER_TOOL_CACHE` and `AGENT_TOOLSDIRECTORY`. **In Prepare** (which has the time budget; Start has 30 s), the agent copies each store entry into it **while hashing every file**, and keeps only entries whose hashes match their manifest. A mismatched entry is evicted from the store and not copied. After a good copy it writes the `<arch>.complete` marker that `@actions/tool-cache` checks. Start only mounts the folder. If the folder is missing at Start, the runner gets an empty one; Start never fails over it. Profiles that share the Docker socket already keep their tool cache in `<work folder>/_tool` (`shared_socket_args`). For them, Start renames the prepared folder to `<work folder>/_tool` right after the work folder is created (one rename on the same file system) and adds no second pair of variables.
- **Harvest:** at runner cleanup, after `docker rm` (so no process of the job can still write), each `<tool>/<version>/<arch>` in the runner's tool cache that has its `.complete` marker and is not in the store is hashed into a manifest and moved into the store (staged, then renamed). Then the runner's directory is removed.
- No directory is shared writable between running jobs, so there are no concurrent-write problems.
- **Per-runner folders are transient and belong to their runner:**
  - **Cleanup** finds the folder through the same `docker inspect` that gives the image: `parse_shared_folders_leftover` also recognises a direct child of `<runner-cache>/tools/runners/` (the root is passed in; it depends on the state dir and is not a core constant). Harvest runs first, then `remove_shared_folders` removes it. For a profile that shares the Docker socket, harvest reads `<work folder>/_tool` when the inspect shows a work-folder mount (a child of `SHARED_WORK_ROOT`), and reads the `tools/runners/<environment>` mount otherwise; either way before `remove_shared_folders`.
  - **Every Start failure path** removes it, together with the other `folders`.
  - **The hourly pass** removes a per-runner folder that is older than one hour and whose environment has no container of the agent (the container listing lives in `docker.rs`, like `check_package_cache` on #298). It tries `remove_tree` first, because a folder no job ever mounted holds only agent-owned copies, and falls back to `remove_shared_folder` with the last runner image, as #298 does.

### 3. Verify and prune pass (hourly, in the agent), for this slice's caches only

- Re-hash every action archive and every tool-store entry; evict mismatches and entries with no manifest.
- **Last use, recorded from real use:**
  - **Action archives:** at cleanup, the agent touches `<sha>.tar.gz.used` for each action named by a `Check if action archive` line in the runner's worker log (the same lines it reads to queue new archives; the lookup is traced on a cache hit too). An archive not used for 14 days is evicted. If the line is ever missing (for example a runner version that stops writing it), an archive with no `.used` expires 14 days after it was built; `.used` is written when the archive is built.
  - **Tools:** there is no reliable signal that a job read a tool, so a tool-store entry **expires 30 days after it was harvested** (its manifest's mtime). A job that still needs that version downloads it, and harvest stores it again, verified. Document this.
- **Disk cap for this slice only:** `GRIDOPS_AGENT_RUNNER_CACHE_MAX_GB` (default 10). It measures only what it can evict, `runner-cache/actions/` and `runner-cache/tools/store/`; per-runner folders and staging are not counted and never cause an eviction. Over the cap: action archives least recently used first, then tool entries oldest harvest first, until under 90% of the cap. #297's Git mirrors and #298's package cache keep their own caps (`GRIDOPS_AGENT_GIT_CACHE_MAX_GB`, `GRIDOPS_AGENT_PACKAGE_CACHE_MAX_GB`), and this slice never deletes in their folders. The docs give the machine's worst case: the three caps plus one tool-store copy per running runner.
- Every eviction is logged at info with the entry, the reason (`hash-mismatch`, `no-manifest`, `unused`, `expired`, `over-cap`) and the bytes freed, plus one summary line per pass.

The integrity pass for #298's package cache (npm `cache verify`, Cargo `.crate` checksums) is a follow-up issue in #298's own `package_cache` module after #298 merges, under that module's lock. It is not in this slice.

### Not in this slice (and why)

- **Docker images:** pulled images already stay on the host, and the agent's prepare reuses them. A pull-through registry mirror adds a service and a second trust path for little gain on a host that keeps its images. Document only.
- **Pinned binaries a workflow downloads itself:** the seam is in each workflow (for example `NEXTEST_URL` in Holler's install script, which already checks a pinned SHA-256). Holler's lossy-host jobs run on Holler's own native runners, not GridOps containers, so the agent cannot serve them. Document only.

### Engineering rules (from the architecture review)

- **Seam:** `#[must_use] DockerRuntime::with_runner_cache(self, cache) -> Self` in its own `impl` block, with a pure `runner_args(environment, shared)`; `DockerRuntime::new` is unchanged. Read-only mounts use `--mount type=bind,...,readonly`, never `-v`, and `actions/` is created before it is mounted.
- **Failures never fail a runner:** a cache error in Prepare, Start or Cleanup is logged and the runner proceeds without that cache. With a helper socket (`GRIDOPS_AGENT_HELPER_SOCKET`), the cache is off and a warning is logged.
- **Cleanup order:** read the worker log with `docker cp` before `docker rm`; harvest after `docker rm` and before `remove_shared_folders`. Archive builds run in a bounded background worker, never inside Cleanup.
- **Untrusted job output:** harvest walks with `symlink_metadata` and never follows a link. It records a link with its target string, refuses a whole entry with an absolute link or one that resolves outside it (reuse `link_out_of`), and refuses anything that is not a regular file, folder or link. Files written by root jobs are copied while hashed into an agent-owned staging folder, then renamed; root-owned folders are removed with `remove_shared_folder`. Owner and repository from the worker log are validated against GitHub's character set with no `..`, and the SHA must be exactly 40 hex characters, before any path or URL is built. The queue is bounded.
- **Locking:** one `Arc<tokio::sync::Mutex>` inside the cloneable runner-cache handle (not a `DockerRuntime` field, so the spawned hourly pass shares it), held per entry so Start never waits for a full re-hash. It covers verify, evict, the archive builder's renames, the tool store, and per-runner folder removal. Start takes the same lock around "create the per-runner folder if missing, then `docker create`", as #298's Start does.
- **Orphan per-runner folders (hourly pass):** under the runner-cache lock, list `docker ps -a` (all states: a stopped container waiting for Cleanup still owns its folder) with the agent's label, keyed by each container's environment label; rename each stale folder (older than one hour, no container) aside under `runner-cache/`; release the lock, then `remove_tree`, falling back to `remove_shared_folder`.
- **Per-runner tool folder:** the per-runner root, `<tool>/` and `<tool>/<version>/` levels are mode 0777; the writable tool mount uses `--mount type=bind` (not `-v`). On `EXDEV` or any other error renaming it to `<work folder>/_tool`, the runner gets an empty `_tool` and the per-runner folder is removed.
- **Git helper:** hardened like #297's (`GIT_TERMINAL_PROMPT=0`, a timeout, no credentials), with the same owner and repository validator; the upstream URL is injectable so AC3 can use a `file://` repository. Archive bookkeeping: `.used` written at build; orphan `.sha256`/`.used` files and stale staging folders are swept by the hourly pass.
- **Settings:** parse `GRIDOPS_AGENT_RUNNER_CACHE_MAX_GB` with #297's warn-and-default form. Rebase onto `master` after #297 and #298 merge and use the shape they leave in `host_runtime_with`, rather than adding a third one.
- **Where the worker log is:** a socket-profile runner runs from `$GRIDOPS_RUNNER_ROOT`, and the runner writes `_diag` beside its own `bin`, so its log is `<runner root>/_diag` on the host (`<SHARED_RUNNERS_ROOT>/<environment>/_diag`). Read it from the host, before `remove_shared_folders`, when the inspect shows a runner-root mount. Otherwise read the image's working directory's `_diag` with `docker cp`. AC7 covers both cases.
- **Testable roots:** the function that picks the harvest source and the log source takes the work root, the runner root and the runner-cache root as parameters (as it already takes the tools root), so tests can use a temporary directory instead of `SHARED_WORK_ROOT`.
- **Queue entries carry owner and repository as separate fields**, so nothing is ever split back out of `<owner>_<repo>` (the owner validator allows `_`).
- **Container paths:** action archives at `/gridops-runner-cache/actions` (read-only), the per-runner tool folder at `/gridops-runner-cache/tools`, with `RUNNER_TOOL_CACHE` and `AGENT_TOOLSDIRECTORY` set to it with `-e`. pl-runner sets `AGENT_TOOLSDIRECTORY=/opt/hostedtoolcache` in its image env and ships no `.env`, so `-e` wins.
- **Docs:** a bad `GRIDOPS_AGENT_RUNNER_CACHE_MAX_GB` logs a warning and uses 10; it does not stop the agent. The integrity section says the hashes protect against damage after harvest, not against a job that planted content before it: the same machine-level trust #298's package cache already accepts.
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
5. Harvest moves only entries with a `.complete` marker, and records a manifest that verifies (test); for a socket-sharing profile it harvests from `<work folder>/_tool` (test fixture for the socket case).
6. The worker-log parser extracts `<owner>/<repo>` and the SHA from `Check if action archive '<owner>/<repo>@<sha>' already exists in cache directory '<dir>'` lines in the format a real pl-runner `Worker_*.log` writes (fixture lines with the `[<timestamp> INFO ActionManager]` prefix), and ignores a line that names no action or carries a malformed SHA, and unrelated lines (test). (A local action `uses: ./…` never reaches this lookup, so it produces no line.)
7. Last use: an archive named by a `Check if action archive` line in a cleaned-up runner's worker log has its `.used` refreshed, and one not named does not, for both a runner whose log is in the image's working directory and a socket-profile runner whose log is in its runner root (test). A tool entry older than 30 days since harvest is evicted (test).
8. The cap evicts least recently used archives first, then the oldest-harvested tools, and never touches anything outside `runner-cache/` (test).
9. Harvest refuses an entry containing an absolute symlink, a link that leads outside it, or a FIFO, and never follows links (test). Worker-log owner, repository and SHA that fail validation are dropped (test).
10. A per-runner tool folder with no container of its environment and older than one hour is removed by the pass, and one in use is kept; per-runner folders do not count toward the cap (test). A Start failure removes the folder (test).
11. `cargo clippy --workspace --all-targets -- -D warnings` and the workspace tests pass. The docs are updated.

## Notes for the implementor

- #297 (branch feat/297-git-cache) and #298 (branch feat/298-package-cache) are implemented in parallel and edit the same `DockerRuntime::start` in `docker.rs`, `main.rs` and `docs/fleet-agent.md`. Keep this slice's code in its own module and functions, and touch the shared spots in as few lines as possible. #298's package cache lives at `<state dir>/package-cache` with `npm/` and `cargo/` (a whole CARGO_HOME) under it. #297's Git mirrors live at `<state dir>/git-cache/`.
- pl-runner image facts: runs as root, HOME=/root, CARGO_HOME=/usr/local/cargo, RUSTUP_HOME=/usr/local/rustup, git 2.43, node at /usr/bin/node. Find its runner directory (the image's working directory) and its default tool-cache path from the image, not from memory.
- `@actions/tool-cache` treats `<tool>/<version>/<arch>` as cached when the sibling file `<arch>.complete` exists. Check this against the action's source before relying on it.
- The workspace lints forbid unwrap/expect/panic and unsafe; clippy pedantic is on.
