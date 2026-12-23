# [Keep a job's work folder in memory, per pool, without root](https://github.com/Performant-Labs/gridops/issues/414)

- Title (Conventional Commit): perf(host-agent): keep a job's work folder in memory, per pool, off by default
- Refs (PR body): #414 (one acceptance item is measured on a CI host after installing, so the PR does not close it)
- Review-rigor: single-review (the coordinator's choice, as for #406). Never lower it.
- uiSurface: false
- Branch: issue-414-work-folder-memory

The issue body below is copied verbatim; **it is the design, and it is decided**. Build on it; do not re-derive it or revisit alternatives. The sections after it are the coordinator's terms, the points the plan must settle, and the rules; they are acceptance criteria too, and they win where they are more specific than the body.

## Issue body (verbatim)

## Problem

A job's work folder (checkout, `node_modules`, build output) is on the host's disk, is thrown away minutes later, and is the largest writer on a busy CI host. Measured over six minutes on one host (2026-12-23, 12:10 to 12:16 AM MST): 18.5 GB written to the device, 10.5 GB of it by job containers, most of that in work folders (inferred: `/tmp` and home hold little). When several jobs start together the drive stalls for a minute or more, with waits of 300 to 400 ms.

#407 (`/tmp` in memory) doesn't cover it: the work folder is a bind mount from the agent's state directory.

## Peaks per job type (sampled every 40 to 80 s, highest of two hosts, so a short peak may be missed)

| Job type | Work folder |
| --- | --- |
| Rust format, lint, and tests | 5,278 MB, still growing when last sampled |
| OpenCode plugin | 1,866 MB |
| Hook and script tests | 1,586 MB |
| Real-Docker tests | 1,414 MB |
| Typecheck, build, and e2e | 1,182 MB |
| Unit tests | 1,175 MB |
| Drift checks | 1,042 MB |
| Web build, lint, and tests | 505 MB |

Processes of these jobs held up to 1,352 MB of memory so far (early samples), and `/tmp` up to 381 MB.

## Design

Docker makes the memory folder; the agent needs no root and the host no setup.

1. At Start, for a pool that has it on, the agent creates a volume with Docker's `local` driver: `type=tmpfs`, `size=<cap>`. One per job, so no job can fill another's.
2. The job's usual path `/var/lib/gridops-agent/work/<environment>` becomes a link to the volume's mountpoint, and the volume is mounted in the runner **at that same usual path**. A container the job starts through the socket gets the same files, because the daemon resolves the link on the host. The server and the runner's registration don't change.
3. Cleanup removes the container, the volume and the link. Leftovers of a crash are removed when the agent starts.

Tried by hand with throwaway containers (Docker 29.1): a sibling reads and writes through the usual path with `-v` and `--mount`; a full folder gives "No space left on device" with `oom_kill 0`; swap at 0.

## Rules

- **Off by default.** A host setting names the pools and their cap in MiB; removing a pool from it turns it off. Other hosts and pools behave exactly as today.
- **The folder counts in the runner's memory limit** (tmpfs pages are charged to the container that writes them), and the runner gets no swap: swap is on the same drive.
- The caps of the work folder and of #407's `/tmp` together must leave the processes enough of the limit (at least 1,536 MiB). Where they don't, the agent refuses the setting with a clear log line and uses the disk.
- **Disk, never a failed Start,** when the setting is missing or wrong, when the host's available memory is below the runner's limit plus a reserve, or when the volume, link or mount can't be made. The log says which.
- **A job that outgrows the cap fails with "No space left on device".** Open files can't be moved to disk part way. So only pools whose every job type has a measured peak well under the cap may turn it on. The agent logs the highest use it saw per job, and warns over 80% of the cap, so a growing job is noticed before it fails.
- The Rust job and unmeasured job types stay on disk. The agent starts a runner before it knows the job, so this is decided by pool: a pool that also serves a label the Rust job asks for can't turn it on until the labels are split.

Suggested first values: cap 2,560 MiB (37% over the highest measured type that would use it), runner limit 5,120 MiB, first on a pool that only serves the merge queue.

## Memory with everything on

Worst case: every runner at its full limit, plus 1,280 MiB for its test database in memory, plus 1 GiB for #406.

| Runners | Limit 4 GiB, as today | Limit 5 GiB, suggested |
| --- | --- | --- |
| 6 | 32.5 GiB | 38.5 GiB |
| 8 | 43 GiB | 51 GiB |
| 10 | 53.5 GiB | 63.5 GiB |
| 12 | 64 GiB | 76 GiB |
| 16 | 85 GiB | 101 GiB |

With 75 GiB for CI, 10 runners fit at 5 GiB. 12 would need the smaller limit, or fewer runners with the folder on. 16 doesn't fit in the worst case either way.

## What still needs care

- The agent can't read inside Docker's volumes. The runner cache's harvest of `_tool` and its reading of Go versions at Cleanup must keep working: a disk folder mounted at `_tool`, or a copy through Docker before the container is removed.
- The probe that reports the work folder's disk, and Cleanup's removal of the folder, must not follow the link.
- The volume's owner and mode must match what the image's user has today.

## Acceptance

- Real Docker tests, not mocks: a job in memory writes nothing to the work root on disk; a sibling reads and writes through the usual path; a full folder ends in a clear error with nothing killed and no other job affected; every fallback above lands on disk with the job running; after Cleanup, a failed Start and an agent restart, no volume and no link is left; with the setting off, the Docker arguments are identical to today's.
- `docs/fleet-agent.md`: the setting, how to choose the cap, how to turn it off.
- After installing: disk writes and stall counts on a host before and after.

## The coordinator's terms (decided)

- **Only the host agent changes.** No API, reconciler, protocol (`gridops-core` wire types), database or web change: that is the point of keeping the usual path through a link. If the plan finds this cannot hold, it **stops and says so** (the operator posts it on #414) instead of widening the scope.
- Off by default; the folder counts in the runner's memory limit; swap zero (`--memory-swap` equal to `--memory`) **for those runners only**; one setting turns it off per pool (remove the pool from it); other hosts and pools exactly as today, byte for byte in their Docker arguments.
- **The setting.** One host-agent environment variable, read where the agent's other `GRIDOPS_AGENT_…` settings are read (`crates/gridops-host-agent/src/main.rs`). Proposed name and form, which the plan confirms or improves and the docs state exactly: `GRIDOPS_AGENT_WORK_IN_MEMORY=<pool>=<cap MiB>[,<pool>=<cap MiB>…]`, for example `merge-queue=2560`. Pool names are 2 to 48 of `[a-z0-9-]`, not starting or ending with `-` (`valid_pool_name` in `crates/gridops-core/src/models.rs`), so `=` and `,` cannot be part of one. Unset or empty: off. An entry that does not parse, a cap of 0, or a pool named twice is refused **with one clear log line at start-up** naming the entry; the rest of the agent starts normally, and the refused pool uses the disk (decide and test whether a malformed entry disables only itself or the whole setting; prefer only itself).

## Points to settle in the plan

1. **How the agent knows a runner's pool, with a wrong match impossible.** Prepare and Start (`crates/gridops-core/src/fleet/protocol/agent.rs`) carry no pool name; adding one is a protocol change and out of scope. What they do carry: the Start bootstrap names the runner. `crates/gridops-host-agent/src/activity.rs` (`fn runner`) already reads it, for both a JIT config (the `.runner` file's `agentName`) and a persistent registration (`name`). The server names every runner `<pool name>-<8 lowercase hex>` (`format!("{}-{suffix}", pool.name)` in `crates/gridops-reconciler/src/main.rs`, `crates/gridops-api/src/resources.rs` and `crates/gridops-core/src/fleet/retry.rs`). So: take off exactly one trailing `-` plus exactly 8 characters of `[0-9a-f]`, and compare **the whole remainder** with a configured pool name for equality. Never a prefix match: with pools `linux`, `linux-x` and `linux-x-queue`, a runner `linux-x-1a2b3c4d` is `linux-x` only. A name that does not end in that suffix, or a bootstrap that cannot be read, matches no pool: disk. Reuse `activity.rs`'s reader (make it shared within the crate) instead of a second JIT decoder. Tests hold the three-pool case and the malformed cases.
2. **Which runners can use it at all.** Only a GitHub Docker runner that shares the socket has the work folder at `/var/lib/gridops-agent/work/<environment>` (`SharedPaths`, `shared_runner`, `shared_socket_args` in `crates/gridops-host-agent/src/docker.rs`; `job_work_folder` in `crates/gridops-core/src/fleet/work_folder.rs`). A runner without the socket, a GitLab runner (`start_gitlab`), the native and Tart paths are unchanged. Say so in the docs.
3. **The volume and the link.** `docker volume create --driver local --opt type=tmpfs --opt device=tmpfs --opt o=size=<cap>m,<uid/gid/mode options>` with a label naming the agent and the environment (so the start-up sweep finds only its own), a name the agent derives from the environment, and `docker volume inspect -f '{{.Mountpoint}}'` for the link target (never assume `/var/lib/docker`). Mount it in the runner with `--mount type=volume,src=<name>,dst=<work path>,volume-nocopy` (or say why not). The link is made atomically under the agent's own `work/` root (no follow, no replace of an existing entry; a pre-existing entry at that path is a fallback to disk, never removed blindly). The tmpfs volume is mounted by the daemon when the runner container starts; check that the link target then exists for siblings, and test it with a real sibling.
4. **Owner and mode.** Today's work folder is made by `create_shared_folder`; the volume's root must have the same owner and mode as the image's user sees there today (state what that is and prove it in the real-Docker test).
5. **`_tool` and the Go versions at Cleanup; the runner cache's mount points at Start.** Today Start makes `<work>/_tool/<tool>/<version>` mount points on the host, mode 0777, and mounts each tool-store unit read-only over them (`runner_args`, `tool_root`, `mounts` in `crates/gridops-host-agent/src/runner_cache/mod.rs`); Cleanup harvests new versions from `<work>/_tool` and reads the checkouts in `<work>` for the Go versions the job asked for (`cleanup_sources`, #378). The agent cannot read or write inside a Docker volume. Decide how each keeps working **for the runner and for a container job started through the socket** (the daemon resolves `<work>/_tool` on the host, through the link, into the volume, not into a mount the runner container alone has). Options named in the issue: a disk folder for `_tool`, or a copy through Docker (a short-lived container with the volume mounted, from the runner's own image, as the agent already removes shared folders through a container) before the volume is removed. Whatever is chosen: a job must not be able to point the harvest or the agent at a path of its choosing (no following a link a job made), the harvest's verification rules are unchanged, and a failure of the harvest or the Go read never fails Cleanup or leaves the volume behind. If the runner cache cannot keep working for memory-folder runners without a change outside the host agent, say so and stop.
6. **Every place that walks, sizes, probes or removes the work root must handle a link safely and never follow one a job made.** At least: Cleanup's removal of shared folders and its parsing of a container's mounts (`parse_shared_folders_leftover_in`, `remove_shared_folders`, `remove_shared_folder` in `docker.rs`; a volume mount's source is the volume, not the work path), the runner cache's walk and sizing (`crate::tree`: `children`, `is_real_dir`, `tree_bytes`, `remove_tree`), the I/O probe's device lookup (`probe.rs`, around `SHARED_WORK_ROOT`), and the start-up sweep. List each and how it is safe (for example `symlink_metadata`, `O_NOFOLLOW`, removing the link itself with `unlink`, never `remove_dir_all` through it).
7. **Available memory and the reserve.** Read `MemAvailable` from `/proc/meminfo` (`probe.rs` already reads it; share that reader, do not write a second). Rule: use memory only when `MemAvailable` ≥ the runner's memory limit + a fixed reserve the plan names (with its reason). **Several runners starting at once** must not all pass on the same reading: hold an in-process reservation of each admitted runner's limit from the check until its container has started (or its Start failed and the reservation is released), and subtract the reservations from the reading. Test with a seam that injects the reading; the copy and the volume themselves stay real Docker.
8. **The #407 fit.** `in_memory_tmp_mib` arrives in the command's `ExecutionConfiguration` (`in_memory_tmp_fits` in `agent.rs`). Refuse (disk, one log line) when `limit − work cap − (tmp cap or 0) < 1536 MiB`. Do not change #407's behaviour or its fit rule.
9. **Highest use and the 80% warning.** Before the volume is removed at Cleanup, read how much of it was used (through Docker; the agent cannot read the volume), log it once per job with the cap, and warn when it exceeded 80% of the cap. If "highest" cannot be had cheaply, the plan names what is logged (for example the use at the end plus the container cgroup's `shmem` peak if readable) and the docs say so honestly. No polling loop that adds load.
10. **Security.** A job must not be able to: redirect the link (it lives in the agent's root on the host; inside the runner the path is the volume's mount, not the link); reach another job's volume by a guessable path in a way it cannot today (a job with the socket can already drive the daemon: state that, and make sure the change adds no new path, for example no volume shared across jobs and no link into another environment's folder); keep files for a later job (one volume per environment, removed at Cleanup, after a failed Start and at agent start; never reused by name).

## The fallback is the most important behaviour

Anything that prevents the memory folder leads to **today's disk folder and a running job**, with **one clear log line** naming the reason (setting missing or malformed, pool not listed, runner name without the pool suffix, caps do not fit the limit, not enough available memory, volume create failed, inspect failed, link failed, mount failed at create or start). Half-made volumes and links are removed on **every** path, including a failed `docker create`, a failed secret feed, a dropped future and an agent restart. A failure that happens after the container was created with the volume (for example at `docker start`) removes the container, the volume and the link and retries the Start on disk once, or the plan says why that is not possible and what happens instead; it never leaves a Start failed that would have succeeded on disk.

## Required tests: the real path

Real Docker with throwaway, test-owned containers and volumes (named and labelled by the test, removed by it on every path), not mocks, in `crates/gridops-host-agent/tests/` (a new file, for example `work_in_memory.rs`, beside `in_memory_tmp.rs`), and unit tests in the modules where they fit. Tests must never touch the GridOps host agent, its runners, its containers or its volumes on the machine; use a test-owned work root (the paths are parameters, as `cleanup_sources` already allows) and a test-owned label.

1. A job in memory writes nothing to the work root on disk.
2. A sibling started through the socket reads and writes through the usual path, with `-v` and with `--mount`.
3. A full folder ends in "No space left on device", with nothing OOM-killed and no other job's volume affected.
4. Every fallback above lands on disk with the job running (setting missing, malformed, pool not listed, prefix-only name match, caps do not fit, memory short via the seam, volume create fails, link path already taken).
5. After Cleanup, after a failed Start and after an agent restart (the start-up sweep), no volume and no link is left.
6. With the setting off, the Docker arguments are identical to today's (byte for byte), for a shared runner, a runner without the socket and a GitLab runner.
7. Pool matching: `linux`, `linux-x`, `linux-x-queue` and the malformed names.
8. Two runners admitted at once never both pass on one memory reading.
9. The `_tool` harvest and the Go-version read still work for a memory-folder runner, and a link a job made inside the folder is not followed.

If a real-Docker test cannot run where Docker is absent, it says so with a clear skip message naming the reason (never a silent pass), following how the crate's existing Docker tests (`docker_runtime.rs`, `in_memory_tmp.rs`) decide this; CI's Rust job must run them where it runs the existing ones. `scripts/check-temp-leaks.sh` fails the suite on leftover temp files, so every test cleans up.

## Scope

- In: `crates/gridops-host-agent/` (not `src/git_cache/`), its tests, `docs/fleet-agent.md` (the setting and its exact form, which runners it applies to, how to choose the cap from the measured peaks, that it counts in the runner's memory limit with swap off, the fallback to disk and its log lines, the usage log and 80% warning, how to turn it off for one pool or the host) and `CHANGELOG.md`.
- **#406 is being built at the same time in `crates/gridops-host-agent/src/git_cache/`**: do not touch that folder, and keep this change's lines in shared files (`main.rs` settings, `docs/fleet-agent.md`, `CHANGELOG.md`) in their own block, apart from any Git cache lines, so the two merge without conflict.
- Out: #402, #405, #409, #410 and #413 are handled elsewhere: leave the reconciler, `fleet/` and the API alone. #407 is on master: do not change its behaviour. Anything else found goes in a note in the handoff for the operator to file, not into this change.

## Rules

- **Light load is a hard rule.** CI runners and other pipeline runs share the machine. Build with `CARGO_BUILD_JOBS=2` and `RUST_TEST_THREADS=2` (set in the environment; keep them for every stage). Never set `CARGO_TARGET_DIR`. No stress or load loops, and no repeated full-suite runs to look for flakes: while working, run only the host-agent crate's tests for the code touched (for example `cargo test -p gridops-host-agent --test work_in_memory`, plus the crate's unit tests of the modules touched), and the full configured suite only where the pipeline requires it. Read `head -4 ~/.machine-state` before each build or test: start one only on `GREEN` with `load1` under 40, wait otherwise, and stop on `RED`.
- **The repository is public:** no production data, real machine names, site addresses or secrets in code, tests, docs or handoffs. Say "a CI host".
- Never touch the GridOps host agent, runners, containers or volumes on this or any other machine; tests make their own.
- No deploy, no tag. Do not merge and do not queue the PR in Mergify: the operator approves the merge.
- Commit messages end with `Co-Authored-By: Claude Opus 5.6 <noreply@anthropic.com>`.
