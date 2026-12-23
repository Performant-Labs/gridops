# Handoff-R: Phase 7 - A job's work folder in memory, per pool (#414)  (combined review)

**Date:** 2026-12-23
**Branch:** issue-414-work-folder-memory
**Issue:** #414
**Diff base:** b155bdb50fff3900f32610384912be4409f4d359   **Diff head:** 71e92e840b2f90676a7c3f70c0124750ef578b5e
**Reuse map:** docs/handoffs/0414-work-folder-memory/brief.md (it has no separate Reuse map section; its reuse instructions are in points 1, 5 and 7)
**Handoff-T reviewed:** docs/handoffs/0414-work-folder-memory/handoff-T-green.md
**Handoff-F reviewed:** docs/handoffs/0414-work-folder-memory/handoff-F.md
**Verdict:** REWORK

## Summary

One blocking finding, in the documentation: the new row of the settings table in `docs/fleet-agent.md` is cut off from its
table by a blank line, so it renders as raw text with pipes. No code change is required.

F extended the existing objects and built no parallel path: `activity.rs`'s runner-name reader, `probe.rs`'s
`/proc/meminfo` reader, `create_shared_folder`, `MAKE_READABLE`, `owned_environments`, `cleanup_sources`, the harvest and
the Go read are all reused. The new submodule `docker/work_in_memory.rs` is justified (nothing managed a named volume with
its own life). The code matches the brief. The holder container is an addition to the issue's design that the design cannot
work without (Docker empties the volume when the runner exits); the pull request body should name it.

## T precondition

Confirmed: T-green reported PASS with no blocking issues (16 of 16 tests, six on a real rootless daemon). Its first advisory
is finding 1 here.

## Findings

| # | Tag | Severity | File:line | Finding | Required change |
|---|---|---|---|---|---|
| 1 | spec | block | `docs/fleet-agent.md:363` | A blank line separates the `GRIDOPS_AGENT_WORK_IN_MEMORY` row from the settings table, so the row is not part of the table and renders as a paragraph of pipes. The brief names this page as a deliverable. | Delete the blank line at 363, so the row follows the `GRIDOPS_AGENT_PLAYWRIGHT_PREFETCH` row. The blank line after the new row stays. |
| 2 | spec | warn | `docs/fleet-agent.md:487` | "The folder counts in the runner's memory limit" and "These runners get no swap" hold for what the runner writes only. What a `container:` or `services:` container, or any sibling, writes is charged to that container, which may have no limit and may swap. The worst-case sum at line 497 does not include the cap for such jobs. | In the same edit if convenient: say that those files are charged to the container that writes them, and that the worst case then adds the cap. Otherwise a follow-up. |
| 3 | spec | warn | `docs/fleet-agent.md:493` | "The host must have the runner's limit plus 2,304 MiB available ..., less the limits of runners that are still starting" can be read as lowering what is needed. The code subtracts the held limits from what is available. | Reword: "what is available, after the limits of runners still starting are taken off, must be at least the limit plus 2,304 MiB". |
| 4 | spec | warn | `docs/fleet-agent.md:464` | The page speaks of the folder per job. A persistent runner keeps one folder across jobs, so it can fill up over several even when each job's peak is under the cap. | State it, or advise listing only pools of ephemeral runners. |
| 5 | spec | warn | `crates/gridops-host-agent/tests/work_in_memory.rs:1570` | `the_agent_reads_the_setting_...` returns `Ok` after an `eprintln!` when `/var/lib/gridops-agent` is readable. libtest hides that output for a passing test, so the skip is silent. It is the only test of the `main.rs` wiring. A CI job in a socket-sharing runner may see that folder (not checked). | Follow-up: check in the CI log whether it runs there; if it does not, find a way to give the binary a test-owned state root, or mark the test ignored with the reason. |
| 6 | spec | warn | `crates/gridops-host-agent/src/docker/work_in_memory.rs:377` | By reading, not exercised: a second Start for an environment whose memory runner is live fails at `make_link`, and `discard` then removes the live runner's holder and its link (the volume stays, as the runner uses it). The brief says a pre-existing entry at the path is never removed blindly. A duplicate Start already empties the shared folders today, and whether the server can send one was not checked. | Follow-up: have a failed `make` remove only what that attempt made (not a link `make_link` found there, nor a holder it did not start). |
| 7 | drift | warn | `crates/gridops-host-agent/src/docker.rs:2200` | The shared roots are now a field (`SharedRoots`), but `parse_shared_folders_leftover_in` still hard-codes `SHARED_WORK_ROOT` and `SHARED_RUNNERS_ROOT`, and the Cleanup call passes the field's roots again as `runner_roots`, which its comment describes as the caches' per-runner roots. | Follow-up: give the function the roots from `self.roots` and drop the constants. |
| 8 | duplication | warn | `crates/gridops-host-agent/src/docker/work_in_memory.rs:283` | `pool_name` repeats `valid_pool_name` and the length rule of `gridops-core`. The brief limits the change to the host agent, which justifies it, but nothing ties the two. | Follow-up: make the core check public and use it. |
| 9 | duplication | warn | `crates/gridops-host-agent/src/docker/work_in_memory.rs:764` | `remove` matches "no such volume" itself, beside the existing `missing` helper in `docker.rs`. | Follow-up: teach `missing` the volume message and call it. |

## Spec compliance

Checked by reading the code, the tests and the docs. Runtime results are T's; no test was run again here.

| Requirement | Compliant | Notes |
|---|---|---|
| Off by default; one variable; `<pool>=<cap MiB>` list | YES | A bad entry turns off its own pool only; a pool named twice is refused. |
| One line per refused entry at start-up; the agent goes on | YES | `parse_setting`. |
| Point 1: one `-` plus 8 lowercase hex, whole-name equality, `activity.rs`'s reader | YES | `pool_of`; the three-pool and malformed cases are tested. |
| Point 2: only a socket-sharing GitHub runner; docs say so | YES | `shared.then(..)`; GitLab returns earlier. |
| Point 3: volume, labels, mountpoint from `inspect`, `volume-nocopy`, link without replace | YES | See finding 6 for the failed-attempt removal. The link target is checked for siblings by the real test, not at run time (the agent cannot look into Docker's folder). |
| Point 4: owner and mode as on disk | YES | Copied from the runner root; the real test compares with a disk runner. The concrete value is not written down anywhere. |
| Point 5: `_tool`, Go versions, mount points; no job link followed; Cleanup never fails over them | YES | Holder lists with `find`, `docker cp` per finished tool, today's harvest and Go read on the copy. |
| Point 6: every place that touches the work root | YES | `remove_shared_folder` now refuses a link; `links_to` and `remove_file` for removal; the probe looks up the root only; the sweep turns only an environment id into a name. |
| Point 7: `MemAvailable`, shared reader, named reserve, in-process hold | YES | 2,304 MiB; read and hold under one lock; released on success, failure and retry. |
| Point 8: `limit - cap - tmp >= 1536`; #394 unchanged | YES | `fits`. |
| Point 9: use logged once, warned over 80% | YES | The use at the job's end, not the highest; the brief allows it and the docs say so. |
| Point 10: security | YES | One volume per environment, never reused; the holder adds nothing a socket holder lacks. |
| `--memory-swap` equals `--memory` for these runners only | YES | `swap_args`; the argument test pins the off case byte for byte. |
| Disk, never a failed Start; one retry on disk after create or start | YES | `start_runner` and `launch`. |
| Nothing left after Cleanup, failed or dropped Start, agent restart | YES | A volume that a container the job left still mounts stays until the next agent start; F documents this. |
| Real-Docker tests, skipped by name where they cannot run | YES | `#[ignore]` with the reason, as `in_memory_tmp.rs`; CI runs neither file's ignored tests. |
| `docs/fleet-agent.md` and `CHANGELOG.md` | NO | Content is there; the settings table is broken (finding 1). |
| Disk writes and stall counts on a host | NOT VERIFIED | Measured after installing; the PR says `Refs #414`. |

## Quality audit

| Area | Result | Notes |
|------|--------|-------|
| API consistency | N/A | No API, protocol, database or web change. |
| Error handling | PASS | Every obstacle returns a reason; Cleanup reads only warn. |
| UI/UX match to spec | N/A | `uiSurface: false`. |
| Accessibility | N/A | No UI. |
| Architecture gate | PASS | No blocking drift or duplication (findings 7 to 9 are warnings). |
| Code organization | PASS | The Docker side is in one submodule; `runner_cache` still knows nothing of Docker. |
| Security | PASS | Names from the volume list are parsed as environment ids; tool names go through `plain_name`; holder has no network, three capabilities and no runner label. |
| Performance | PASS | No polling; one more small container per memory runner; one `volume ls` at agent start, bounded to 60 s. |
| Visual regression | N/A | No visual surface. |
| Naming consistency | PASS | |
| Test quality (`testing/test-quality.md` §7) | PASS | Each test names one behaviour and asserts behaviour; the count fits the feature; T showed that eight single breaks are caught. See finding 5. No test to delete or merge. |

## Visual diff results (visual / web projects only)

N/A.

## Scope check

F delivered the phase scope. The diff touches the host agent, its tests, `docs/fleet-agent.md`, `CHANGELOG.md` and the run's
handoffs. `src/git_cache/`, the reconciler, `fleet/`, the API and `gridops-core` are untouched.

## Rework (REWORK only)

Rework kind: production
Files:
- docs/fleet-agent.md

## Advisory notes

- Nothing has run on a rootful daemon, which CI hosts use, and CI does not run the six real-daemon tests. The operator should
  watch the first runner after installing.
