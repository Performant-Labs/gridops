# [#394](https://github.com/Performant-Labs/gridops/issues/394) host-agent: size-capped tmpfs /tmp in runner containers

- Title (Conventional Commit): feat(host-agent): keep a runner's /tmp in memory, per pool
- Refs (PR body): #394 (the trial comes after the PR, so the PR does not close it)
- Rigor: single-review. uiSurface: false. Do not lower the rigor. If the pipeline refuses single-review for a change that contains a database migration, report it and stop.

Part of epic #346. Follows #393.

## The issue body (as filed)

### Problem

On the high-loss host, a runner container's `/tmp` sits in its overlay on the host's root disk. Test suites use `/tmp` for throwaway trees that are deleted within seconds or minutes: git repositories, SQLite databases, scratch homes. These writes still reach the disk.

Measured with a replay of one consumer's OpenCode test job:
- each shard (of three) writes 274–526 MiB over 100–140 s;
- each shard makes 282–317 fsyncs, almost all on files under `/tmp`. Of 906 fsyncs across the three shards, 393 go to SQLite databases and their WAL files, and only 30 go to git.

**Wear:** the host's drive is 30% worn (Percentage Used, from SMART). At the rate measured since its last boot, about 3.5 TiB a day, the rest of its rated life lasts on the order of two months. So bytes written matter as much as pressure.

### Fix

The agent adds `--tmpfs /tmp:rw,nosuid,nodev,size=<cap>` to every runner container it creates.
- **Charged to the job:** tmpfs pages count against the container's memory cgroup, so `/tmp` usage comes out of the job's own `--memory` limit.
- **Cap:** set well under that limit, for example a quarter of it with a ceiling of 4 GiB. A job that fills `/tmp` gets ENOSPC instead of pushing its container into OOM.
- **Exec:** `exec` stays allowed, since tests run binaries from `/tmp`.
- **Setting:** a host-level setting. It applies to every repository's jobs on the host and can be turned off per host.

Not in scope:
- **The work folder:** it is a host bind mount that container jobs also use, and its size (checkout plus `node_modules`, about 2 GiB per job) is too big for RAM inside the job's limit.
- **Container jobs' own `/tmp`:** these are separate containers that the job starts.

### Plan

1. Wait until #393 has run through a few busy hours, so this change is measured on its own.
2. Build it with unit tests for the argument and the cap.
3. Prove it on the high-loss host:
   - the same job's container cgroup `wbytes` and the host's write rate, before and after;
   - PSI full avg60/avg300 over comparable busy periods;
   - no job failing on `/tmp` space or memory.

### Done when

- [ ] Runner containers on the high-loss host have a size-capped tmpfs `/tmp`.
- [ ] Before/after write bytes and PSI are recorded here.
- [ ] No regressions in the jobs that ran there.

## Scope for this change (2026-12-22) — wins where it differs from the body above

This replaces the "Setting" and "Cap" parts of the issue:

- The option is **set per pool** and **off by default**, not host-wide.
- The cap is **1 GB**. `/tmp` in memory counts toward the runner's own 4 GB memory limit, so a pool turns it on only if its jobs have room.
- With the option off, runner containers are created exactly as today.

New measurements on the high-loss host:

| Job of one consumer | Written per job |
|---|---|
| Hook tests | about 3.9 GB |
| OpenCode plugin tests | about 2.8 GB |
| Unit tests | about 2.0 GB |

- After more than 200 GB written in an hour, the disk was slow in 42% of 10-minute periods. Under 120 GB it was 9%.
- 32% of the drive's rated life is used, up from 10% in August.

Trial before any rollout: one pool, one hook-test job, before and after. It must write at least 1 GB less. The pull request does not run the trial or change any pool.

## Work

The runner container's arguments are built in `crates/gridops-host-agent/src/docker.rs` (`create_args`, called from `start_runner`). The wire type that carries a profile's settings to the agent is `ExecutionConfiguration` in `crates/gridops-core/src/fleet/protocol/agent.rs`, which is `deny_unknown_fields`. Prefer the smallest change.

Points to settle in the plan, and prove in tests:

1. **How a per-pool setting reaches the host agent that creates the container.** What does an older agent do when it meets the new field, and what does an older control plane do (it must not send it, or must tolerate its absence)? A mixed fleet must keep working, with the option simply not applied. Follow the version approach of 9290306 (protocol version, fields left out when a session settles on the older version) if the field needs a wire change.
2. **/tmp in memory counts toward the runner's own memory limit (4 GB).** Refuse, or clearly report, a cap that does not fit the pool's limit. Decide what a job sees when /tmp is full: "no space left on device" (ENOSPC), not an out-of-memory kill, and prove it.
3. **`nosuid,nodev`, but executable:** tests run programs from /tmp. Permissions must be those of a normal /tmp (mode 1777).
4. **What else uses /tmp in a runner container at start** (the runner itself, mounted files, sockets, the start script, the secret feed). Turning the option on must not hide something the runner needs.
5. **With the option off, the container's arguments are byte for byte what they are today.** A test holds that.
6. **Migration:** prefer no migration. If one is needed, take the next free number (0063 at the time of writing) and check it again before the PR: #402 also adds migrations and lands first. Single-review rigor with a migration: if refused, report and stop.

## Tests

- Unit tests for the argument, the cap, the default (off), and the old/new version cases.
- A test with a real container only if this machine allows it with a throwaway container of your own (named, labelled and removed by the test; never touch the GridOps host agent, runners or containers). If it does not, say plainly in the PR that it was not run and why.
- Do not run the trial. The PR body describes it (one pool, one hook-test job, before and after; it must write at least 1 GB less) and how to turn the option off again.

## Constraints

- The repository is public: no production data, real machine names, site addresses or secrets in code, tests, docs or the PR.
- No deploy, release or tag. Never contact the live GridOps server or its database. Never change a pool, budget or route.
- Run only the tests of the crates you change while working, plus the configured suite where the pipeline requires it. `CARGO_BUILD_JOBS=2` and `RUST_TEST_THREADS=2` stay set; no repeat runs to look for flakes.
- Do not merge and do not queue the PR in Mergify: the operator approves the merge.

## Acceptance

- [ ] A pool can turn on a 1 GB in-memory /tmp for its runner containers; off by default.
- [ ] Option off: the container arguments are identical to today's (test).
- [ ] Option on: `--tmpfs /tmp:rw,nosuid,nodev,exec,mode=1777,size=<cap>` (or the equivalent the plan settles on), with the cap refused or reported when it does not fit the pool's memory limit.
- [ ] A mixed fleet keeps working: an older agent or older control plane does not break; the option is simply not applied.
- [ ] A full /tmp gives ENOSPC, not an OOM kill (proved, in a real throwaway container if this machine allows it, otherwise stated as not run).
- [ ] The PR body describes the trial and how to turn the option off.
