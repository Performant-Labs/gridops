# Handoff-T-green: Phase 7 - A job's work folder in memory, per pool (#414), round 2

**Date:** 2026-12-23
**Branch:** issue-414-work-folder-memory
**Issue:** #414
**Handoff-F reviewed:** docs/handoffs/0414-work-folder-memory/handoff-F.md (round 2)
**Handoff-T-red:** docs/handoffs/0414-work-folder-memory/handoff-T-red.md

**Verdict: PASS.** No production code must change.

## Changes to the suite in this round

Both are in `crates/gridops-host-agent/tests/work_in_memory.rs`, for the two points under F's "Tests that look wrong".

1. **The binary test skipped silently, and on too much** (R's finding 5). It returned early wherever `/var/lib/gridops-agent`
   could be read, which includes a socket-sharing runner's container, where CI may run it.
   - Outside a container, a readable folder still skips it.
   - Inside one (`/.dockerenv`), it skips only when `work/` holds a link.
   - A skip writes a `SKIPPED` line past libtest's capture, so it shows in the log.
   - The agent under test now starts with a cleared environment, so the caller's agent settings do not reach it.
2. **No test covered a second Start of a live runner** (R's finding 6). Added
   `a_second_start_of_a_live_runner_leaves_its_folder_in_memory_alone`, against the stand-in `docker`: the second Start
   succeeds, and the containers (by id), volume and link are the same.

## GREEN confirmation

```
cargo test -p gridops-host-agent --locked --test in_memory_tmp --test work_in_memory -- --include-ignored
in_memory_tmp:   ok. 3 passed; 0 failed
work_in_memory:  ok. 17 passed; 0 failed; 0 ignored
```

Six of the 17 run on a real, rootless Docker 29.1.

Breaks made alone in a scratch copy, each caught by the named test:

| Break | Test that failed |
|---|---|
| A second Start does not look for the runner's container first | `a_second_start_of_a_live_runner_...` |
| No second try on disk | `every_obstacle_...` |
| The sweep removes nothing | `a_volume_still_in_use_...` |

The eight breaks of the previous round were not run again.

The binary test, run inside a throwaway, network-less container:

| `/var/lib/gridops-agent/work` in the container | Result |
|---|---|
| A runner's own folder | Ran and passed |
| Holds a link | `SKIPPED` line shown, link left in place |

The container needs the host's CA certificates mounted: without them the agent stops before the point the test checks.

**One red run, caused by my check.** The scratch copy shared the run's target directory, and Cargo gave its workspace
crates the same file names, so the last mutant stayed in place and `a_volume_still_in_use_...` failed in the first crate
suite run. After `cargo clean -p gridops-host-agent -p gridops-core` and a rebuild from the real sources, everything
passed. Anyone who repeats a break this way should clean those two crates afterwards.

## Tier 1 results

| Check | Result |
|---|---|
| `cargo fmt --all -- --check` | PASS |
| `cargo clippy -p gridops-host-agent --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` | PASS |
| `sh scripts/check-temp-leaks.sh cargo test -p gridops-host-agent --locked` (clean rebuild) | PASS: exit 0, every test file 0 failed, no entries left in the temporary directory |
| `in_memory_tmp` with `--include-ignored` (#394, real daemon) | PASS: 3 passed |
| Agent starts, reads the setting, sweeps (real binary) | PASS |
| Test-owned containers and volumes left behind | PASS: none with a `gridops` name or the test label |

F's results match. The other crates' tests were not run: the change is inside the host agent.

## Tier 2 results

| Check | Method | Result |
|---|---|---|
| Coverage per criterion | Table below | PASS |
| Test quality | The new test names one behaviour, uses the stand-in and failed under its break; nothing to merge or delete | PASS |
| R's blocking finding (settings-table row) | Read `docs/fleet-agent.md`: the blank line is gone | PASS |
| R's findings 2 to 4 (docs) | Read; the worst-case sums (71 and 88.5 GiB) add up | PASS |
| R's findings 7 and 9 (code) | Cleanup passes every root to the parser; `missing` knows the volume message; suite green | PASS |
| F's changed test helper in `docker.rs` | Passes the same two default roots as before; no assertion changed | PASS |
| Type safety | Clippy with warnings denied | PASS |
| Error handling, data integrity, security | Fallbacks, failed and dropped Start, two Starts at once, second Start, sweep, job-made links | PASS |
| API and protocol | No change to core, API, reconciler, web, migrations or `src/git_cache/` | PASS |
| Migration safety, Playwright | No schema or UI change | N/A |

## Acceptance criteria status

| Criterion | Status and test |
|---|---|
| Nothing on the work root on disk | PASS: `a_job_and_its_containers_share_...` |
| Siblings read and write with `-v` and `--mount`; owner and mode as today; no swap | PASS: same test |
| Full folder errors, nothing killed, no other job affected | PASS: `a_full_folder_...` |
| Every fallback lands on disk with one line | PASS: `every_obstacle_...`, `every_fallback_...`, `a_tool_cache_that_cannot_...` |
| Nothing left after Cleanup, failed or dropped Start, restart | PASS: `cleanup_a_failed_start_...`, `a_failed_or_dropped_...`, `cleanup_removes_...`, `a_folder_in_memory_goes_with_...`, `a_volume_still_in_use_...` |
| A retried Start leaves a live runner's folder alone | PASS: `a_second_start_of_a_live_runner_...` |
| Off: identical Docker arguments | PASS: `the_docker_arguments_...` |
| Pool matching | PASS: `only_a_runner_...` |
| Two at once never share a reading | PASS: `two_runners_...` |
| Harvest and Go read; job links not followed | PASS: `the_harvest_...` |
| Use logged once, warned over 80% | PASS: `the_use_of_the_folder_...` |
| Setting form and refused entries | PASS: `every_obstacle_...`, `the_agent_reads_...` |
| `docs/fleet-agent.md` and `CHANGELOG.md` | PASS, by reading |
| Disk writes and stall counts on a host | NOT VERIFIED: measured after installing, so the PR says `Refs #414` |

## Blocking issues

None.

## Advisory notes

1. CI does not run the six real-daemon tests (`#[ignore]`d), and nothing has run on a rootful daemon, which CI hosts use.
   Watch the first runner after installing.
2. F's remaining case of R's finding 6 (Docker fails to answer the first look for the container, then recovers at once)
   was not exercised. The first break above shows what follows: the retry fails and the live runner's link is taken.
3. CI's own run of the binary test was not observed. The container check used `ubuntu:24.04`, not a runner image.
