# Handoff-T-green: Phase 6 - A job's work folder in memory, per pool (#414)

**Date:** 2026-12-23
**Branch:** issue-414-work-folder-memory
**Issue:** #414
**Handoff-F reviewed:** docs/handoffs/0414-work-folder-memory/handoff-F.md
**Handoff-T-red:** docs/handoffs/0414-work-folder-memory/handoff-T-red.md

**Verdict: PASS.** No production code must change. One documentation defect is listed first under the advisory notes.

## Changes to the suite in this phase

All in `crates/gridops-host-agent/tests/work_in_memory.rs`. F flagged no test as wrong.

- Removed the temporary `Contract` trait; `DockerRuntime` has all four methods.
- Added three tests against the stand-in `docker` (CI runs them), for behaviour F added that no test covered:
  - `a_tool_cache_that_cannot_be_prepared_in_memory_puts_the_folder_on_disk`
  - `a_folder_in_memory_goes_with_a_runner_container_that_is_already_gone` (Cleanup, and the recovery of a cut-short Start)
  - `a_volume_still_in_use_does_not_fail_cleanup_and_goes_at_the_next_start`
- The stand-in gained one failure word, `mount-points`.

## GREEN confirmation

```
cargo test -p gridops-host-agent --locked --test work_in_memory -- --include-ignored
test result: ok. 16 passed; 0 failed; 0 ignored; finished in 36.89s
```

These are the 13 tests from Phase 4 and the three new ones; six run on a real, rootless Docker 29.1.

The tests fail when the behaviour is removed. Each break below was made alone in a scratch copy of the tree, and the named test failed:

| Break | Test that failed |
|---|---|
| Cleanup of a gone container keeps the folder | `a_folder_in_memory_goes_with_...` |
| Recovery of a cut-short Start keeps the folder | `a_folder_in_memory_goes_with_...` |
| A failure to make the mount points is ignored | `a_tool_cache_that_cannot_be_prepared_...` |
| The link stays while the volume does | `a_volume_still_in_use_...` |
| No second try on disk | `every_obstacle_...` |
| Held memory not subtracted | `two_runners_...` |
| A dropped Start removes nothing | `a_failed_or_dropped_...` |
| Pool matched by prefix | `only_a_runner_...` |

## Tier 1 results

| Check | Result |
|---|---|
| `cargo fmt --all -- --check` | PASS |
| `cargo clippy -p gridops-host-agent --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` (CI's flags) | PASS |
| `sh scripts/check-temp-leaks.sh cargo test -p gridops-host-agent --locked` | PASS: every test file 0 failed, no entries left in the temporary directory |
| `cargo test -p gridops-host-agent --locked --test in_memory_tmp -- --include-ignored` (#394, real daemon) | PASS: 3 passed |
| Agent starts, reads the setting, sweeps (real binary, in `the_agent_reads_the_setting_...`) | PASS |
| Docker containers, volumes and images before and after the runs | PASS: 7, 5 and 38 both times; none with a `gridops` name |

F's results match. The other crates' tests were not run: the change is inside the host agent.

## Tier 2 results

| Check | Method | Result |
|---|---|---|
| Coverage per criterion | Table below | PASS |
| Test quality | Each new test names one behaviour, uses the cheapest tier (stand-in) and failed under its own break | PASS |
| Type safety | Clippy with warnings denied | PASS |
| Error handling | Each fallback, the failed and dropped Start, unreadable Cleanup, volume in use | PASS |
| Data integrity | Two Starts at once, sweep beside live and ended runners and another agent's | PASS |
| API and protocol | The diff touches the host agent, docs and CHANGELOG only; `src/git_cache/` untouched | PASS |
| Security | Setting validation, whole-name pool match, job-made links not followed, only an environment id becomes a name in the sweep | PASS |
| Migration safety, Playwright | No schema or UI change | N/A |

## Acceptance criteria status

| Criterion | Status and test |
|---|---|
| Nothing on the work root on disk | PASS: `a_job_and_its_containers_share_...` |
| Siblings read and write with `-v` and `--mount`; owner and mode as today; no swap | PASS: same test |
| Full folder errors, nothing killed, no other job affected | PASS: `a_full_folder_...` |
| Every fallback lands on disk with one line | PASS: `every_obstacle_...`, `every_fallback_...`, `a_tool_cache_that_cannot_...` |
| Nothing left after Cleanup, failed or dropped Start, restart | PASS: `cleanup_a_failed_start_...`, `a_failed_or_dropped_...`, `cleanup_removes_...`, the two other new tests |
| Off: identical Docker arguments | PASS: `the_docker_arguments_...` |
| Pool matching | PASS: `only_a_runner_...` |
| Two at once never share a reading | PASS: `two_runners_...` |
| Harvest and Go read; job links not followed | PASS: `the_harvest_...` |
| Use logged once, warned over 80% | PASS: `the_use_of_the_folder_...` |
| Setting form and refused entries | PASS: `every_obstacle_...`, `the_agent_reads_...` |
| `docs/fleet-agent.md` and `CHANGELOG.md` | PASS on content, by reading; see advisory 1 |
| Disk writes and stall counts on a host | NOT VERIFIED: measured after installing, so the PR says `Refs #414` |

## Blocking issues

None.

## Advisory notes

1. **The settings table in `docs/fleet-agent.md` is broken.** A blank line separates the `GRIDOPS_AGENT_WORK_IN_MEMORY` row from its table, so it renders as plain text with pipes. Fix: delete the blank line above that row.
2. **Container jobs and the memory limit.** tmpfs pages are charged to the container that writes them. What a `container:` job or a sibling writes is therefore not in the runner's limit (the cap still bounds it), and can be swapped if that container has swap. The docs say the folder counts in the runner's limit without this qualification.
3. **Persistent runners.** The docs speak of the folder per job. A persistent runner keeps one folder across jobs, so it can fill up over several.
4. **A second Start for an environment whose runner is live** would remove its holder and link: the link is taken, and the cleanup of the failed attempt takes both. A duplicate Start is already destructive today (it empties the shared folders), and I found no check in `dispatch.rs` that stops one reaching the helper. Whether the server can send one was not checked.
5. CI does not run the six real-daemon tests (`#[ignore]`d), and nothing has run on a rootful daemon, which CI hosts use. Watch the first runner after installing.
