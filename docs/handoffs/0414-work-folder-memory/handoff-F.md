# Handoff-F: Phase 5, round 2 - A job's work folder in memory, per pool (#414)

**Date:** 2026-12-23
**Branch:** issue-414-work-folder-memory
**Issue:** #414

With `GRIDOPS_AGENT_WORK_IN_MEMORY=<pool>=<cap MiB>[,...]`, a listed pool's socket-sharing GitHub runners keep their work folder in memory. All 16 of T's tests pass, six of them on a real Docker daemon. It has not run on a rootful daemon, which is what the CI hosts use.

## Round 2: R's findings

The blocking finding is fixed. Of the eight warnings, five are fixed, one does not hold, one is for T, and one stays as it is.

| # | Finding | Result |
|---|---|---|
| 1 (block) | Settings-table row cut off | Fixed: the blank line is gone. |
| 2 | Memory limit and swap of other containers | Fixed in the docs: files count in the limit of the container that writes them, which may have no limit and may swap. The worst case for such jobs adds the cap (71 GiB for 8 runners, 88.5 GiB for 10). `CHANGELOG.md` now speaks of what the runner writes. |
| 3 | "less the limits of runners that are still starting" | Fixed: reworded as a subtraction from what is available. |
| 4 | Persistent runners | Fixed: the docs say to list only pools of ephemeral runners, and why. |
| 5 | Silent skip of the binary test | Not changed: it is a test. See "Tests that look wrong". |
| 6 | A second Start removes a live runner's holder and link | **Does not hold.** `start_runner` first looks for the runner's container and, if it exists, answers with it. It never reaches `make` (`evidence.md`, last entry). I ran a second Start in a scratch copy against T's stand-in: it succeeded, and the container, holder, volume, link and runner root stayed. I added only a comment on `Folder::make`. |
| 7 | Hard-coded roots in `parse_shared_folders_leftover_in` | Fixed: it takes every root from its caller and uses `is_direct_child` for all of them. |
| 8 | `pool_name` repeats `valid_pool_name` | Left: sharing it means changing `gridops-core`, which the brief rules out. For the operator to file. |
| 9 | "no such volume" matched beside `missing` | Fixed: `missing` knows the message and `remove` calls it. |

One case of finding 6 remains, by reading: if Docker fails to answer that first look for a reason other than "no such object", and answers again right after, the Start goes on as if there were no container.

## What was done

- `src/docker/work_in_memory.rs` (new): the setting, who gets it, the memory check, the volume with its link and holder, Cleanup's reads, the sweep.
- `src/docker.rs`: Start's launch is its own function, so it can run a second time on disk. Cleanup reads and removes the folder in memory. The three shared roots are now a field.
- `src/runner_cache/mod.rs`: lists the mount points to make, and which finished tools the harvest would take.
- `src/runner_cache/go.rs`: exposes two read limits and whether the Go read is on.
- `src/activity.rs`: its reader of the runner's name is shared within the crate.
- `src/probe.rs`: its `/proc/meminfo` reader is shared, and gives `MemAvailable`.
- `src/main.rs`: reads the setting and sweeps before the first command.
- `docs/fleet-agent.md`, `CHANGELOG.md`: the setting, its limits, how to choose the cap, the log lines, turning it off.

The paths under `src/` are in `crates/gridops-host-agent/`.

## Design decisions

- **The holder.** Docker empties a tmpfs volume when its last running container exits, and the runner exits before Cleanup (T's finding). So a second container of the runner's image sleeps until Cleanup and keeps the volume mounted. The alternative, reading the folder before the runner exits, is not possible: the agent does not know when that is.
- **Order at Start:** pool, fit, available memory, then volume, mountpoint, link, holder, owner and mode. The first obstacle gives the one log line. Everything made so far is removed before the Start goes on on disk.
- **Order at Cleanup:** remove the runner, log the use, copy out, remove holder, volume and link, then harvest from the copy. The memory is free before the slow part, and no process of the job can change the copy.
- **What is copied out:** only finished tools the store lacks, each with its own `docker cp`, so one that cannot be copied does not lose the others. Copying all of `_tool` would also write unfinished downloads to disk.
- **A dropped Start** removes its folder in the background, but only if the runner's container does not exist. If it does, the runner may be running, and its Cleanup removes the folder.
- **If the tool cache's mount points cannot be made in the volume**, the runner goes on disk. That keeps its cached tools; staying in memory would lose them.
- **The sweep** gives up after 60 s, so a Docker that hangs does not keep the agent from starting. It warns when the setting is on and is silent otherwise, since a machine without Docker has nothing to sweep.

### Every place that touches the work root (brief, point 6)

| Place | Why a link is safe |
|---|---|
| Making the link | `symlink` never replaces what is there; an existing entry means disk |
| Removing the link | `unlink`, and only when it leads to that environment's volume |
| Cleanup's parsing of mounts | A volume's source is not under the work root, so it is not taken for a folder |
| `remove_shared_folder` | Now refuses a link; before, the daemon would have followed it |
| Runner cache at Start | Does not touch the host path; the holder makes the mount points |
| Harvest and Go read | Run on the agent's own copy, with today's checks unchanged |
| Walks inside the volume | `find` in the holder, which follows no link and has no host path but the runner root, read-only |
| I/O probe | Looks up the root itself, never a child; unchanged |
| Sweep | Reads each link itself; only an environment id ever becomes a name or a path |

## Reuse / extend-vs-new

- Extended, as the brief asks: `activity.rs`'s name reader, `probe.rs`'s `/proc/meminfo` reader, `create_shared_folder`, `MAKE_READABLE`, `owned_environments`, `cleanup_sources`, the harvest and the Go read.
- New: the submodule. Nothing in the crate managed a named volume with its own life.
- `pool_name` repeats `valid_pool_name`, which is private in `gridops-core` and out of scope.

## Architecture notes for A

- New private submodule `docker::work_in_memory`. It uses `docker.rs`'s helpers; `runner_cache` does not depend on it.
- New public methods on `DockerRuntime`: `with_work_in_memory`, `sweep_work_in_memory`, and for tests `with_shared_roots` and `with_available_memory`.
- No change to the API, reconciler, protocol, database or web. No new dependency. `src/git_cache/` is untouched.
- The scope cap: this touches seven source files. I did not propose a split, because it is one feature of one component and T's suite covers it as a whole.

## Deviations from spec / wireframe

- The issue's design has no holder; it cannot work without one.
- The use logged is the use at the job's end, not the highest, as T settled. The docs say so.
- The volume's owner and mode are set from the holder, not by `uid`/`gid`/`mode` mount options, which would be wrong on a rootless daemon.
- The brief asks to check that the link's target exists for siblings. At run time the agent checks only that Docker gave an absolute path of the volume's own and that the volume mounts. The agent's user cannot look into Docker's folder. T's real-Docker test covers siblings.

## Tier 1 self-check (incl. tests now GREEN)

```
cargo fmt --all -- --check                                   clean
cargo clippy -p gridops-host-agent --all-targets (CI flags)  clean

cargo test -p gridops-host-agent --locked --test work_in_memory -- --include-ignored
test result: ok. 16 passed; 0 failed; 0 ignored; finished in 49.74s

sh scripts/check-temp-leaks.sh cargo test -p gridops-host-agent --locked
every test file: 0 failed
the run left no entries in its temporary directory
```

- After the real-Docker run, no `gridops-work` container or volume was left.
- One comment changed after these runs; format and clippy ran again after that.
- I did not run the other crates' tests: nothing in them changed.

## Evidence appendix

`docs/handoffs/0414-work-folder-memory/evidence.md`

## Tests that look wrong (for T)

- **Finding 5:** `the_agent_reads_the_setting_...` returns `Ok` when the user can read `/var/lib/gridops-agent`, so the skip is silent. That would happen in a CI job whose runner shares the socket, because the folder exists there (I did not check CI). The skip looks wider than needed. With the stand-in `docker`, the sweep can only act on links in `/var/lib/gridops-agent/work`, so it would do to skip only when that folder holds a link.
- **Finding 6:** no test covers a second Start of a live runner with its folder in memory. One against the stand-in is short: start twice, then check that the second succeeds and that the containers, volume and link are the same.

## Known issues

- **Not run on a rootful daemon.** The operator should watch the first runner after installing.
- **CI does not run the six real-Docker tests.** They are `#[ignore]`d, like the crate's existing one.
- **Disk writes and stall counts before and after** are still to be measured on a CI host, so the pull request should say `Refs #414`.
- **The memory check covers only the moment of starting**, as the brief decided. A runner that has just started has not filled its limit yet, so several started one after another can together be promised more than the host has. The docs tell the operator to count the worst case.
- **A volume that a leftover container of the job still mounts** stays, with a warning, until the agent next starts. It holds its memory until that container ends.

## Files changed

Round 2 changed `docker.rs`, `docker/work_in_memory.rs`, `docs/fleet-agent.md`, `CHANGELOG.md` and the three handoff files. The whole change:

- `crates/gridops-host-agent/src/docker/work_in_memory.rs` (new)
- `crates/gridops-host-agent/src/docker.rs`
- `crates/gridops-host-agent/src/runner_cache/mod.rs`
- `crates/gridops-host-agent/src/runner_cache/go.rs`
- `crates/gridops-host-agent/src/activity.rs`
- `crates/gridops-host-agent/src/probe.rs`
- `crates/gridops-host-agent/src/main.rs`
- `docs/fleet-agent.md`
- `CHANGELOG.md`
- `docs/handoffs/0414-work-folder-memory/handoff-F.md`, `evidence.md`, `decisions.md`
