# Handoff-T-red: Phase 4 - A job's work folder in memory, per pool (#414)

**Date:** 2026-12-23
**Branch:** issue-414-work-folder-memory
**Brief / wireframe reviewed:** docs/handoffs/0414-work-folder-memory/brief.md; no wireframe (`uiSurface: false`)

## A precondition

N/A. At `single-review` no architecture review runs before T-red, so these tests settle the brief's "points to settle in the plan". R should judge the choices below.

## Read this first: Docker empties the volume when the runner exits

The issue's design cannot work exactly as written. Docker's `local` driver unmounts a tmpfs volume as soon as no running container uses it, and an ephemeral runner exits by itself **before** Cleanup. Tried by hand on Docker 29.1: a file written by a container was gone once that container had exited, with the container not yet removed. So "a copy through Docker before the container is removed" finds an empty folder, and so does a reading of its use.

This needs no change outside the agent, so I did not stop. **Something else must hold the volume mounted from Start to Cleanup.** The prototype used a small second container per runner ("the holder": the runner's own image, `sleep`, no network, all capabilities dropped except `CHOWN`, `FOWNER` and `DAC_OVERRIDE`). It also does the work the agent cannot do inside a volume: owner and mode, `_tool` mount points, reading the use, and being the source of `docker cp`. The tests do not require a holder; they require what it makes possible.

Costs to put in the docs: one more small container per such runner, and the folder's memory stays in use from the runner's exit until its Cleanup.

## The contract F builds

All in `crates/gridops-host-agent`. The tests call four methods on `DockerRuntime`:

| Method | Meaning |
|---|---|
| `with_work_in_memory(self, setting: &str) -> Self` | The value of `GRIDOPS_AGENT_WORK_IN_MEMORY`. Logs one line per refused entry. |
| `with_shared_roots(self, root: &Path) -> Self` | For tests: `work/`, `runners/`, `externals/` under `root` instead of `/var/lib/gridops-agent`. |
| `with_available_memory(self, read: impl Fn() -> Option<u64> + Send + Sync + 'static) -> Self` | For tests: the available memory in MiB. The last call wins. |
| `async fn sweep_work_in_memory(&self)` | The sweep at agent start. Works without the setting. |

The test file has a trait, `Contract`, with the same four methods, each failing with "#414: ... yet". An inherent method wins over a trait method, so the tests use F's as soon as it exists. I remove the trait in Phase 6.

| Point in the brief | Settled as |
|---|---|
| Setting | The brief's form. A bad entry (no `=`, bad pool name, cap not a positive whole number) disables only its own pool. A pool named twice is refused altogether, with one line. |
| 1. Pool | Exactly one `-` plus 8 lowercase hex taken off the runner's name; the rest must equal a listed pool. JIT and persistent registrations. |
| 3. Volume | Name contains the environment id. `type=tmpfs`, `o` has `size=<cap>m`. A label's value contains the environment id. Mounted with `--mount type=volume,...,volume-nocopy`. The usual path is a link to the `Mountpoint` that Docker reports. |
| 3. Whose it is | The sweep takes only its own agent's volumes, told apart by the work root: two agents may share a daemon. |
| 4. Owner and mode | Whatever a disk folder shows inside the runner. Do not pass the agent's uid as a mount option: it is wrong on a rootless daemon, which is what the tests run on here. The prototype copied owner and mode from the runner root, mounted beside the volume. |
| 7. Reserve | **2,304 MiB**: the runner's test database in memory (1,280) plus the Git cache (1,024, #406), which come on top of the limit. Memory needs `available - held >= limit + 2304`. Unknown memory means disk. |
| 8. Fit | `limit - cap - tmp >= 1536`, else disk. |
| 9. Use | The use at the job's **end**, not the highest: one line at Cleanup with "work folder", `<used> MiB` and `<cap> MiB`; WARN over 80%, else INFO. Say so in the docs. |
| Swap | `--memory-swap` equals `--memory`, for these runners only. |
| Fallback after create | The Start is tried again on disk, once, whether create or start failed. |

**Log lines.** Each fallback gives exactly one line with "work folder" and "on disk", plus the word for its reason (any case): `memory limit`, `available`, `volume`, `mountpoint`, `link`, `create`, `start`, or the pool's name for a refused entry. With the setting missing or empty: no warning and no mention of the setting.

## Tests authored

One file, `crates/gridops-host-agent/tests/work_in_memory.rs`. The first seven need no daemon and run in CI. The other six need a real one and are `#[ignore]`d with the reason, as in `in_memory_tmp.rs`, so **CI does not run them**.

| Test | Pins (brief's required test) |
|---|---|
| `the_docker_arguments_change_only_for_a_listed_pools_runner_that_shares_the_socket` | Off: byte for byte today's arguments for a shared runner, one without the socket and GitLab; the last two also when their pool is listed. On: only the mount and the swap differ (6) |
| `only_a_runner_whose_whole_pool_name_is_listed_gets_its_work_folder_in_memory` | `linux`, `linux-x`, `linux-x-queue`, malformed names, unreadable bootstrap, persistent (7) |
| `every_obstacle_leads_to_the_disk_a_running_runner_and_one_line_saying_why` | Every fallback with its line, both sides of the fit and memory limits, refused entries (4) |
| `two_runners_starting_together_never_both_count_on_the_same_memory` | The hold, and its release after a Start and after a failed one (8) |
| `a_failed_or_dropped_start_leaves_no_volume_and_no_link` | Failed on disk too; dropped during `docker create` (5) |
| `cleanup_removes_the_folder_in_memory_even_when_nothing_can_be_read_from_it` | Cleanup succeeds with the setting gone and every read failing (5) |
| `the_agent_reads_the_setting_names_each_refused_entry_once_and_sweeps_at_start` | The real binary: the variable, one line per bad entry, the sweep with and without the setting |
| `a_job_and_its_containers_share_the_folder_as_on_disk_and_nothing_of_it_is_on_disk` (real) | Owner and mode equal the disk runner's, limits, pages charged to the runner, siblings with `-v` and `--mount` (1, 2) |
| `a_full_folder_is_an_error_that_kills_nothing_and_takes_no_other_jobs_room` (real) | (3) |
| `every_fallback_runs_the_job_with_its_folder_on_disk` (real) | Ten cases, including a volume the kernel refuses to mount (4) |
| `cleanup_a_failed_start_and_the_sweep_at_start_leave_no_volume_and_no_link` (real) | The sweep takes crash leftovers and a link alone; it spares running runners, ended ones waiting for Cleanup, and another agent's (5) |
| `the_harvest_and_the_go_versions_survive_the_runner_and_follow_no_link_of_the_job` (real) | Stored tools in the runner, an empty writable place for a container job, the harvest of what each added, Go versions, links in place of a tool, `_tool`, a checkout and `go.mod` (9) |
| `the_use_of_the_folder_is_logged_once_with_its_cap_and_warned_of_over_80_percent` (real) | Point 9 |

Siblings are started by the test on the same daemon, not from inside the runner: the daemon resolves the path in the same way.

## RED confirmation

```
cargo test -p gridops-host-agent --test work_in_memory -- --include-ignored
test result: FAILED. 0 passed; 13 failed; 0 ignored
```

It compiles; format and clippy (CI's flags) are clean. In the worktree:

- 12 tests: `not implemented: #414: DockerRuntime cannot take a test-owned state folder yet`
- `the_agent_reads_the_setting_...`: `expected one line with GRIDOPS_AGENT_WORK_IN_MEMORY and "typo=lots", got []`

The first message only says that a test hook is missing, because today's paths are constants. **So I also ran the suite in a scratch copy that had the hooks but not the feature.** All 13 failed there, on behavior:

| Test | Failing output with only the hooks |
|---|---|
| `the_docker_arguments_...` | not in memory (reached only after all the "off" comparisons passed on today's code) |
| `only_a_runner_...` | `linux-x=2560, runner linux-x-1a2b3c4d: left: false right: true` |
| `every_obstacle_...` | `the largest cap: left: false right: true` |
| `two_runners_...` | `exactly one of the two may be in memory: [false, false]` |
| `a_failed_or_dropped_...` | `the folder was never in memory, so this shows nothing` |
| `cleanup_removes_...` | not in memory |
| `the_agent_reads_...` | as in the worktree |
| `a_job_and_its_containers_...` | `memory and swap limits: left: "1677721600 3355443200" right: "1677721600 1677721600"` |
| `a_full_folder_...`, `the_harvest_...`, `the_use_...` | `on ext2/ext3, not in memory` |
| `every_fallback_...` | `malformed: expected one line with "work folder", "on disk"..., got []` |
| `cleanup_a_failed_start_...` | not in memory |

**The tests can be satisfied.** A throwaway prototype in the scratch copy passed all 13 (42 s, on a rootless Docker 29.1), and the crate's unit, `docker_runtime`, `docker_gitlab`, `runner_cache`, `in_memory_tmp` and `playwright_cache` tests. The other test files of the crate were not run with it.

**They notice breaks.** Ten single breaks of the prototype each failed the test meant for them: nothing holding the volume, prefix match, held memory not counted, hold not subtracted, hold never released, sweep taking another agent's, sweep taking live ones, no guard on a dropped Start, mode not copied, no retry on disk.

No container, volume or image of the tests was left on the daemon.

## Notes for F

1. **A holder must not carry the label `io.gridops.fleet.environment`.** The package cache and the hourly passes count every container with it as a runner. A test checks this.
2. **Runner cache at Start.** `make_mount_points` works on the host path, which is now a link: it must not run for these runners. The mount points (`_tool`, `<tool>`, `<version>`, mode 0777) must be made inside the volume.
3. **At Cleanup**, a volume's mount source is `<volumes>/<name>/_data`, so `parse_shared_folders_leftover_in` and `cleanup_sources` do not see the work folder. Copy `_tool` and the checkouts' `go.mod` and workflow files out (`docker cp` keeps links as links), then run today's harvest and Go read on the copy.
4. **`container:` jobs** see `<work>/_tool` in the volume without the runner's own mounts: empty places, a clean miss, as today.
5. **The I/O probe needs no change**: it looks up the work root itself, never a child.
6. **`valid_pool_name` is private in `gridops-core`**, which is out of scope: the agent needs its own small check.
7. **Volume removal** fails while any container mounts it. A job could have started one that does.
8. **The stand-in `docker`** answers `run`, `exec` and `cp` without real output, and only the templates it knows. If F needs another command or template, it is listed under "docker calls the stand-in could not answer": say so in the handoff and I extend it.
9. **Still on disk** for these runners: writes into a cached tool (the overlay's upper folder, under `runner-cache/tools/overlays`), the runner root, and what the harvest copies out. None is in the work root. Say so in the docs.
10. **Tests cover no docs.** The brief's list for `docs/fleet-agent.md` and `CHANGELOG.md` still applies.

## Not covered

- A rootful daemon, which is what the CI hosts use: the only rootful one here serves real runners. The operator should watch the first runner after installing.
- Disk writes and stall counts before and after (the acceptance item measured on a CI host).
- The reading of `/proc/meminfo` itself: the tests inject the value.

## Ready for F

Confirmed: RED is valid. F may implement against these tests.
