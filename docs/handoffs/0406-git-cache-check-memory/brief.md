# [perf(host-agent): the Git cache's history check writes a full second copy of the mirror to disk](https://github.com/Performant-Labs/gridops/issues/406)

- Title (Conventional Commit): perf(git-cache): check a mirror's history in memory, up to an amount an operator sets per host
- Refs (PR body): #406 (one acceptance item is measured on a CI host after installing)
- Review-rigor: single-review (the operator's choice, 2026-12-22)
- uiSurface: false
- Branch: issue-406-git-cache-check-memory

The issue body and its two comments below are copied verbatim. The comments **decide the design** and override the body where they differ: the check cannot avoid the copy (measured), so the copy goes in memory, up to a fixed amount an operator sets per host, off by default. Build on that; do not re-derive it or revisit alternates. The sections after the comments are the operator's points for the plan, the required tests and the rules; they are acceptance criteria too.

## Issue body (verbatim)

## Problem

Before the Git cache serves history from a mirror, `check` in `crates/gridops-host-agent/src/git_cache/store.rs` proves what a client would get (#315): `git pack-objects` packs the whole history of every want ref, `git index-pack --stdin` writes that pack into a scratch repository beside the mirror, and `git fsck --connectivity-only` checks it there. The scratch repository is then deleted.

So each check writes a full second copy of the mirror to the host's disk, and a check follows every fetch that changes the mirror.

Measured on one CI host on 2026-12-22 (agent build 712, one mirror of a large repository, 5-second samples per cgroup):

- One check writes about 510 MB (548, 511, 511 and 511 MB in four checks).
- It ran 9 times between 8:14 PM and 9:27 PM MST.
- Most checks take 5 to 8 s. Two took 13.8 s and 18.7 s; the disk's average wait was 78 to 355 ms in most of their samples, for every job on the host.

The check is not the only heavy writer on that host, and it does not explain every spike there. It is a large one that the agent itself can remove.

## First: can the check avoid the copy?

Before writing code, find out whether the same proof works without a full second copy, for example a scratch repository that shares objects with the mirror (alternates), or checking the pack as it streams.

Use that only if it is just as strict. It must still fail when the pack that `pack-objects` makes lacks an object the mirror has. That is the failure of #315: a stale bitmap made packs incomplete while the mirror itself was whole. A scratch repository that borrows the mirror's objects could find the missing object there and pass, so it needs a test with exactly that mirror.

## Otherwise: make the copy in memory

- The check itself does not change: the same pack, the same `index-pack`, the same `fsck`, the same results.
- The scratch repository goes on a memory file system when there is room, and on disk, as today, when there is not.
- There is a size cap. A copy that would exceed it goes to disk.
- It never uses memory promised to runners. The room is what is left after the memory of the runners the host may hold, not what happens to be free at that moment.
- If the copy runs out of room part way, the check runs again on disk. Running out of room is never recorded as a broken mirror, which would cause a rebuild.
- Copies left behind by a crash or a restart are removed at start, in memory as on disk.

## Acceptance

- [ ] The choice between the two approaches is written down with its reason, before the code.
- [ ] Every existing test of the check passes unchanged, and an incomplete pack from a whole mirror still fails the check.
- [ ] Tests: memory short from the start, the cap exceeded, room running out part way, and leftovers after a restart.
- [ ] If memory is used: a test that memory promised to runners is never counted as room.
- [ ] `docs/fleet-agent.md` says where the copy goes, the cap, and how to turn the memory copy off.
- [ ] Measured on a CI host after installing: disk writes per check, before and after.

## Out of scope

Writes by CI jobs and their test databases, and the drive itself.

Related: #315, #346, #401.



## Comment 1: the check cannot avoid the copy (verbatim)

**First question answered: the check can't avoid the copy, so the copy should move to memory.**

The "second copy" is the pack file itself. `git index-pack` has to store the pack to resolve its deltas, so a scratch repository that shares the mirror's objects saves nothing, and it also hides the failure this check exists for. Tested with git 2.53.0 on this repository's own history:

| Scratch repository | Written | `fsck` on a pack that lacks one blob the source has |
|---|---|---|
| on its own, as today | 66 MB | fails (exit 2) |
| sharing objects through alternates | 66 MB | **passes (exit 0)** |

Comparing object lists instead (the pack's against a revision walk) would drop the content check that `index-pack` does on every object, so it isn't as strict.

**Open point for the design:** the host agent doesn't know how much memory the server has promised to runners, or what the jobs' sibling containers may use. So "room left after the runners' memory" can't be worked out from what the agent sees today. It needs either that number from the server, or a fixed amount an operator sets aside for the check (off by default).



## Comment 2: design decided (verbatim)

**Design decided: a fixed amount of memory per host, set by the operator, off by default.**

The host agent doesn't know how much memory the server has promised to runners, so it can't work out the room itself. An operator sets an amount for the check and takes it out of the host's runner budget. For the mirror measured above, 1 GB is enough: one check writes about 510 MB.

This changes two acceptance items:

- "Memory promised to runners is never counted as room" becomes: the check never uses more than the set amount, all checks together, and the documentation tells the operator to leave that amount out of the runner budget.
- The check goes to disk, as today, when the amount isn't set, is too small for the mirror, runs out part way, or the host is short of available memory. That is never recorded as a broken mirror and never fails a job.



## The design, as the operator restated it

- The check cannot avoid the copy (comment 1). Alternates are ruled out: they save no writes and hide the failure of #315. Comparing object lists is ruled out: not as strict.
- The copy goes in memory, up to a **fixed amount an operator sets per host, off by default** (comment 2). This replaces the body's "room is what is left after the runners' memory", because the agent doesn't know what the server promised to runners. The operator takes the amount out of the host's runner budget, and the docs must say so.
- The check itself does not change: the same pack, the same `index-pack`, the same `fsck`, the same results.

The first acceptance item ("the choice between the two approaches is written down with its reason, before the code") is met by comment 1 and this section; the plan restates it in a sentence and the PR body links the comment.

## Points to settle in the plan

1. **Where the memory comes from.** The agent runs as a systemd service (`deploy/systemd/gridops-host-agent.service`: `User=gridops-agent`, `PrivateTmp=true`, `ProtectSystem=full`, `StateDirectory=gridops-agent`). Look at what its unit allows, and at whether it can use an existing tmpfs (for example `/dev/shm`, or a `RuntimeDirectory=` under `/run`) or needs its own. The place must be **proven to be a memory file system before use** (for example `statfs` and the tmpfs magic), **private to the agent** (a directory only the agent's user can read, mode 0700, made fresh, not a predictable shared path another user could pre-create), and **never reachable from job containers** (not under any path the agent bind-mounts into a runner or job container; say how that is guaranteed). If the unit should change (for example a `RuntimeDirectory=`), change the shipped example unit and say so in the docs; an operator's installed unit is theirs to update.
2. **How the cap is enforced.** An existing tmpfs is usually far larger than the amount allowed, so its own limit is not enough: the agent must hold the pack **and** its index (everything the scratch repository holds) within the amount. With several mirrors checked at once, **the total counts**: a reservation shared across concurrent checks. Decide how a check knows its size before or while it writes (for example the mirror's on-disk pack size as an up-front estimate to decide whether to try memory at all, and a watch on bytes written, or a per-check sized tmpfs, which needs privilege the agent may not have). A check that cannot reserve room goes to disk at once; it does not wait for room.
3. **Whether memory is really free at that moment.** The amount being set aside does not prove it: if the machine is short of available memory (for example `MemAvailable` in `/proc/meminfo` below what the check would reserve plus a margin), use the disk. Name the rule and the margin.
4. **What an agent memory limit in the unit, if any, would do.** tmpfs pages are charged to the cgroup of the process that writes them; a `MemoryMax=` on the agent's unit would then count the copy and could get the agent OOM-killed or throttled. Say what the unit has today, what the docs tell the operator, and make sure the agent cannot be killed by its own check.

## The fallback is the most important behaviour

Memory not configured, not available, too small for this mirror, or full part way: the check runs on disk, as today. Running out of memory room is **never** recorded as a broken mirror, never starts a rebuild, and never fails or delays a job's fetch beyond what a check on disk costs. Telling "out of room" apart from "the pack is incomplete" must not weaken the check: an `index-pack` or `fsck` failure while room ran out is retried on disk, and only the disk result counts. The memory is freed **before** the disk check starts, on every path, including a cancelled check (the future dropped, the timeout) and a restart of the agent.

## Required tests: the real path

Real `git` and a real memory file system, not a mocked one. Tests go in `crates/gridops-host-agent/tests/git_cache.rs` (and unit tests in the module where they fit):

1. A whole mirror passes in memory, and nothing is written beside the mirror.
2. An incomplete pack from a whole mirror still fails in memory (the case of #315).
3. The mirror is larger than the amount: the check runs on disk and passes.
4. The room runs out part way: the check runs again on disk and passes, the mirror is not marked broken, no rebuild starts, and a waiting job's fetch is served.
5. The machine is short of available memory from the start: disk.
6. Two mirrors checked at once never hold more than the amount together.
7. Leftovers in memory are removed when the agent starts.
8. Not configured: exactly today's behaviour.

Every existing test of the check passes **unchanged**. If a test cannot run where no memory file system exists, it must say so (a clear skip message naming the reason, never a silent pass) and be **required in CI**: CI's Rust job runs on Linux (`.github/workflows/ci.yml`, `scripts/check-temp-leaks.sh cargo test --workspace --locked`), where a tmpfs exists; make a missing tmpfs fail there rather than skip (for example an environment variable CI sets). Note that a container's default `/dev/shm` is 64 MB: keep test mirrors small and let tests point the memory root at a test-owned directory on a real tmpfs. `scripts/check-temp-leaks.sh` fails the suite on leftover temp files, so every test cleans up its memory directory. A test seam for "short of available memory" and "room runs out part way" may inject the reading or the limit, but the copy itself must be real git writing to a real tmpfs.

## Scope

- In: `crates/gridops-host-agent/src/git_cache/` (`store.rs`: `check`, `check_pack`, and the store's start-up sweep), its configuration (a new `GRIDOPS_AGENT_GIT_CACHE_…` setting for the amount, read where the other Git cache settings are read; unset or 0 means off), the shipped systemd unit only if point 1 needs it, tests in `crates/gridops-host-agent/tests/git_cache.rs`, `docs/fleet-agent.md` (where the copy goes, the setting and its unit, that the amount must be left out of the host's runner budget, the fallback to disk, how to turn it off) and `CHANGELOG.md`.
- Out: #407 (runners' `/tmp` in memory) is on master already; do not change it. #402, #405, #409, #410 and #413 (the hourly garbage collection) are handled elsewhere: leave the reconciler, `fleet/` and the API alone. Anything else found goes in a note in the handoff for the operator to file, not into this change.

## Rules

- **Light load is a hard rule.** CI runners and other pipeline runs share the machine. Build with `CARGO_BUILD_JOBS=2` and `RUST_TEST_THREADS=2` (set in the environment; keep them for every stage). Never set `CARGO_TARGET_DIR`. No stress or load loops, and no repeated full-suite runs to look for flakes: while working, run only the host-agent crate's Git cache tests (`cargo test -p gridops-host-agent --test git_cache`, plus the crate's unit tests for the module), and the full configured suite only where the pipeline requires it. Read `head -4 ~/.machine-state` before each build or test: start one only on `GREEN` with `load1` under 40, wait otherwise, and stop on `RED`.
- **The repository is public:** no production data, real machine names, site addresses or secrets in code, tests, docs or handoffs. Say "a CI host".
- Never touch the GridOps host agent, runners or containers on this or any other machine; tests make their own temporary mirrors and memory directories.
- Commit messages end with `Co-Authored-By: Claude Opus 5.6 <noreply@anthropic.com>`.
