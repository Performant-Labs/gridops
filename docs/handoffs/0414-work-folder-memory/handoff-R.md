# Handoff-R: Phase 7 - A job's work folder in memory, per pool (#414)  (combined review, round 2)

**Date:** 2026-12-23
**Branch:** issue-414-work-folder-memory
**Issue:** #414
**Diff base:** b155bdb50fff3900f32610384912be4409f4d359   **Diff head:** 19c78a3a0322f8c37ae07f898a7e02c57ad8886a
**Reuse map:** docs/handoffs/0414-work-folder-memory/brief.md (it has no separate Reuse map section; its reuse instructions are in points 1, 5 and 7)
**Handoff-T reviewed:** docs/handoffs/0414-work-folder-memory/handoff-T-green.md
**Handoff-F reviewed:** docs/handoffs/0414-work-folder-memory/handoff-F.md
**Verdict:** PASS

## Summary

No blocking finding. Round 1's blocker (the settings-table row in `docs/fleet-agent.md`) is fixed, and the work matches
the brief.

F extended the existing objects and built no parallel path: `activity.rs`'s runner-name reader, `probe.rs`'s
`/proc/meminfo` reader, `create_shared_folder`, `MAKE_READABLE`, `owned_environments`, `cleanup_sources`, the harvest and
the Go read are all reused. The new submodule `docker/work_in_memory.rs` is justified (nothing managed a named volume with
its own life). The holder container is an addition to the issue's design that the design cannot work without (Docker
empties the volume when the runner exits).

## Round 1 findings

| Round 1 | Now |
|---|---|
| 1 (block, table row) | Fixed: the row follows the `GRIDOPS_AGENT_PLAYWRIGHT_PREFETCH` row. |
| 2, 3, 4 (docs) | Fixed. The worst-case sums (71 and 88.5 GiB) add up. |
| 5 (silent skip of the binary test) | Fixed by T: it skips less often and the skip is written past libtest's capture. |
| 6 (second Start) | Withdrawn: round 1 was wrong. `start_runner` answers with an existing container before anything is made (`docker.rs:241-244`), and T added a test. What remains is finding 1 below. |
| 7, 9 (code) | Fixed. |
| 8 (`pool_name`) | Left, with a reason: finding 2 below. |

## T precondition

Confirmed: T-green round 2 reported PASS with no blocking issues (17 of 17 tests in `work_in_memory.rs`, six on a real
rootless daemon; the crate's suite under the temp-leak check).

## Findings

| # | Tag | Severity | File:line | Finding | Required change |
|---|---|---|---|---|---|
| 1 | spec | warn | `crates/gridops-host-agent/src/docker/work_in_memory.rs:382` | By reading: if Docker fails to answer the first look for a live runner's container (not "no such object") on a repeated Start and then recovers at once, `make` fails at the link and `discard` removes the live runner's holder and link. The brief says an existing entry is never removed blindly. It needs both a repeated Start and a transient Docker error, and that path already empties the shared folders today. | Follow-up: have a failed `make` remove only what that attempt made. |
| 2 | duplication | warn | `crates/gridops-host-agent/src/docker/work_in_memory.rs:283` | `pool_name` repeats `valid_pool_name` and the length rule of `gridops-core`. The brief limits the change to the host agent, which justifies it, but nothing ties the two. | Follow-up: make the core check public and use it. |

## Spec compliance

Checked by reading the code, the tests and the docs. Runtime results are T's; no test was run again here.

| Requirement | Compliant | Notes |
|---|---|---|
| Off by default; one variable; `<pool>=<cap MiB>` list | YES | A bad entry turns off its own pool only; a pool named twice is refused. |
| One line per refused entry at start-up; the agent goes on | YES | `parse_setting`. |
| Point 1: one `-` plus 8 lowercase hex, whole-name equality, `activity.rs`'s reader | YES | `pool_of`; the three-pool and malformed cases are tested. |
| Point 2: only a socket-sharing GitHub runner; docs say so | YES | `shared.then(..)`; GitLab returns earlier. |
| Point 3: volume, labels, mountpoint from `inspect`, `volume-nocopy`, link without replace | YES | See finding 1. The link target is checked for siblings by the real test, not at run time (the agent cannot look into Docker's folder). |
| Point 4: owner and mode as on disk | YES | Copied from the runner root; the real test compares with a disk runner. |
| Point 5: `_tool`, Go versions, mount points; no job link followed; Cleanup never fails over them | YES | The holder lists with `find`, `docker cp` per finished tool, today's harvest and Go read on the copy. |
| Point 6: every place that touches the work root | YES | `remove_shared_folder` refuses a link; `links_to` and `remove_file` for removal; the probe looks up the root only; the sweep turns only an environment id into a name. |
| Point 7: `MemAvailable`, shared reader, named reserve, in-process hold | YES | 2,304 MiB; read and hold under one lock; released on success, failure and retry. |
| Point 8: `limit - cap - tmp >= 1536`; #394 unchanged | YES | `fits`. |
| Point 9: use logged once, warned over 80% | YES | The use at the job's end, not the highest; the brief allows it and the docs say so. |
| Point 10: security | YES | One volume per environment, never reused; the holder adds nothing a socket holder lacks. |
| `--memory-swap` equals `--memory` for these runners only | YES | `swap_args`; the argument test pins the off case byte for byte. |
| Disk, never a failed Start; one retry on disk after create or start | YES | `start_runner` and `launch`. |
| Nothing left after Cleanup, failed or dropped Start, agent restart | YES | A volume that a container the job left still mounts stays until the next agent start; documented in F's handoff and logged. |
| Real-Docker tests, skipped by name where they cannot run | YES | `#[ignore]` with the reason, as `in_memory_tmp.rs`; CI runs neither file's ignored tests. |
| `docs/fleet-agent.md` and `CHANGELOG.md` | YES | Each in its own block. |
| Public repository: no real machine names or secrets | YES | None seen in the diff. |
| Disk writes and stall counts on a host | NOT VERIFIED | Measured after installing; the PR says `Refs #414`. |

## Quality audit

| Area | Result | Notes |
|------|--------|-------|
| API consistency | N/A | No API, protocol, database or web change. |
| Error handling | PASS | Every obstacle returns a reason; Cleanup reads only warn. |
| UI/UX match to spec | N/A | `uiSurface: false`. |
| Accessibility | N/A | No UI. |
| Architecture gate | PASS | No blocking drift or duplication (finding 2 is a warning). |
| Code organization | PASS | The Docker side is in one submodule; `runner_cache` still knows nothing of Docker. |
| Security | PASS | Names from the volume list are parsed as environment ids; tool names go through `plain_name`; the holder has no network, three capabilities and no runner label. |
| Performance | PASS | No polling; one more small container per memory runner; one `volume ls` at agent start, bounded to 60 s. |
| Visual regression | N/A | No visual surface. |
| Naming consistency | PASS | |
| Test quality (`testing/test-quality.md` §7) | PASS | Each test names one behaviour and asserts behaviour; the count fits the feature; T showed that single breaks are caught. No test to delete or merge. |

## Visual diff results (visual / web projects only)

N/A.

## Scope check

F delivered the phase scope. The diff touches the host agent, its tests, `docs/fleet-agent.md`, `CHANGELOG.md` and the run's
handoffs. `src/git_cache/`, the reconciler, `fleet/`, the API and `gridops-core` are untouched. `origin/master` has moved by
one commit (#411) since the base; a trial merge has no conflict.

## Advisory notes

- Nothing has run on a rootful daemon, which CI hosts use, and CI does not run the six real-daemon tests. The operator should
  watch the first runner after installing.
- The pull request body should name the holder container (`gridops-work-<environment>`), which the issue's design does not
  have.
