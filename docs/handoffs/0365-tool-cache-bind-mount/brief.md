# Brief: #365: bind-mount the tool cache read-only into the work folder instead of copying it at Prepare

Title (Conventional Commit): perf(host-agent): mount the tool cache read-only into the work folder instead of copying it at Prepare

Issue: #365 (epic #346). Rigor: in-session (fast-tracked by the operator).

## The defect

`DockerRuntime::prepare` (`crates/gridops-host-agent/src/docker.rs`) calls `RunnerCache::fill_runner_tools` (`runner_cache/mod.rs`) for every GitHub Prepare.
- It copies, and hashes, every entry of `runner-cache/tools/store/<tool>/<version>/<arch>/` into `tools/runners/<environment>/`. On a busy host that store is 1.2 GB, and Prepares come about once a minute.
- For a runner that shares the Docker socket, every runner on that host, Start then renames that folder to `<work>/_tool` (`start_args` → `move_into_work_folder`). `<work>` is a host path that both the runner and its sibling job containers see, and `<work>/_tool` is the runner's `RUNNER_TOOL_CACHE`.
- So the copy is used, but it costs about 1.1 GB of writes per Prepare. Measured at 40–67 MB/s on the agent's cgroup while Prepares run, and 0.01 MB/s otherwise.

## Constraints (fixed; do not revisit)

- The agent runs as an unprivileged user (`User=gridops-agent`, `NoNewPrivileges=true`, no capabilities; its only privilege is the `docker` group). It **cannot** call mount(2) on the host. No unit, capability or privileged-container change. All mounts are made by Docker at container create, exactly as #357 does for Playwright (`crates/gridops-host-agent/src/playwright_cache.rs`: per-entry `--mount type=bind,…,readonly`, eviction by rename into `evicted/` and deletion once no container mounts it).
- **Hardlinks are rejected.** A root job could change a tool for every later runner.
- A job, root included, must not be able to change the store.

## Required behaviour

1. **No copy at Prepare.** Prepare no longer copies or hashes tool-store entries. Its writes stay O(MB) regardless of store size.
2. **Read-only mounts at Start.** For every verified store entry, Start adds a read-only bind mount into the runner's tool cache, inside the work folder for a socket-sharing runner. Each mount's target is a host path under `<work>/_tool`. The runner container sees the tools there, so `actions/setup-node`, `actions/setup-go` and other JS actions running in the runner hit the cache.
3. **The completion marker is visible only where the tool files are.** `@actions/tool-cache` treats a version as cached only when `<tool>/<version>/<arch>.complete` exists, and then uses `<tool>/<version>/<arch>`. A **container job** (`container:` in a workflow) starts its container through the socket by the host path `<work>`, where Docker's nested mounts do not exist, only empty mount-point folders.
   - The marker therefore must **not** be a real file in `<work>/_tool` next to an empty mount point. A container job would see "cached", get an empty folder on its PATH and fail.
   - Make the marker part of what is mounted. For example, mount a store-side `<tool>/<version>` folder that holds `<arch>/` and `<arch>.complete`, read-only, at `<work>/_tool/<tool>/<version>`. Or choose another layout with the same property.
   - Record the choice and the reason in `decisions.md`.
4. **Empty mount points are harmless for every runner.** In a container job, the empty mount-point folder must read as a clean cache miss: no marker, and writable by the job, so the toolkit can download into it.
   - The agent pre-creates each mount-point folder itself, before `docker create`, with the same open modes `shared_folder` gives today. Docker then never creates it as root.
   - `<work>/_tool/` and `<work>/_tool/<tool>/` stay writable, so a job can add a version the store lacks. It is harvested at Cleanup as today.
5. **Harvest and removal never touch the store.** Cleanup's harvest runs on the host, where the mounts do not exist. It sees only the underlying folders: empty mount points, or a container job's own download.
   - Harvest never takes an empty mount point.
   - A version that is already in the store is not re-harvested.
   - The work folder's removal never follows into a store entry.
6. **No mount outlives its container.** Docker drops the mounts with the container, so there is nothing to unmount. Cleanup removes the empty mount-point folders with the work folder. At agent start, crash recovery handles leftover work folders as it does today, and must not fail on mount-point folders.
7. **Eviction never breaks a running job.** Same rule as #357: an evicted entry is renamed aside and deleted only once no runner container mounts it. The hourly pass lists the containers.
8. **Verification stays.** The hourly pass keeps re-hashing the store and evicting mismatches. Jobs can't write the store, so per-Prepare hashing is dropped.
9. **The non-shared path keeps working.** A GitHub runner that does not share the socket gets its tools read-only without a copy too, under `/gridops-runner-cache/tools`, with the same marker rule. Keep its current tests green and change only the ones that assert the copy.
10. **Sweep.** Look for any other per-Prepare copy (in `prepare`: the externals cache is filled once per image; check the git, package and Playwright caches) and fix any in the same change. List what you checked in `decisions.md`.
11. **Docs.** `docs/fleet-agent.md` (runner cache section) and the doc comments on `RunnerCache` describe the new layout.
12. **Unchanged:** the setting names, GitLab runners, the cap and expiry, and the action-archive cache.

## Tests (T writes them first; RED before F)

- **A socket-sharing Prepare makes no tools copy.** With a store of tens of MB, a socket-sharing Prepare writes under 1 MB in total under the cache (outside `store/`) and in the work folder. RED on today's code.
- **The same holds for a non-shared Prepare,** and its tools still reach the runner (by mount).
- **Start mounts each verified entry read-only,** at the chosen targets. None is mounted for an entry without a manifest. The env (`RUNNER_TOOL_CACHE`, `AGENT_TOOLSDIRECTORY`) is unchanged.
- **The marker rule.** In the host view of `<work>/_tool` (no mounts), no `<arch>.complete` exists for a mounted version, and every mount-point folder is empty and writable.
- **Harvest** skips empty mount points and versions already in the store, and takes a new version a job added.
- **Eviction while mounted** keeps the files readable until no container mounts the entry.
- **Real container-job check (the real path, not a mock).** On the build host, with the pl-runner image if it is present locally (otherwise say which image):
  1. Reproduce a container job's view: a container started with the host work folder bind-mounted as its work folder and the empty, agent-made mount-point folders present.
  2. Run the real `@actions/tool-cache` `find` and `cacheDir` logic, or the real `actions/setup-node` and `actions/setup-go` entry points, for one version that is in the store and one that is not, both as root and as the runner's uid.
  3. Both must succeed: a clean miss, then a download into the folder.
  4. Also show that the runner container itself, with the read-only mounts, gets a cache hit for the stored version.
  5. Record the commands and output in the T handoff, headless only.
  6. **If any case fails and no layout makes the empty mount points harmless for every runner, stop and report. Do not ship.**

## Done when (after merge, on the busy host; verified by the orchestrator, not the pipeline)

- The host agent's cgroup writes stay under 5 MB/s across several Prepares.
- A real `actions/setup-node` or `actions/setup-go` step hits the cache.
- A job can still add a new version under `<tool>/`.
- No mount outlives its container, and the mount-point folders are removed.
- A real container job with setup-node/setup-go, for a stored and an unstored version, succeeds.
- A Playwright job on that host downloads nothing (carried over from #357).

## Public repo

gridops is public. Do not name hosts, tailnets, runners or links in code, commits or docs. Say "a busy host" or "production".
