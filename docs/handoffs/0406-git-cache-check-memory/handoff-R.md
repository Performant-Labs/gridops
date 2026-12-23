# Handoff-R: Phase 1 - git-cache: check a mirror's history in memory, up to an amount set per host  (combined review, fix round on PR #416)

**Date:** 2026-12-23
**Branch:** issue-406-git-cache-check-memory
**Issue:** #406
**Diff base:** e8c6f121d2c8a0f2c88b9851bd2ea46d31bbf37a   **Diff head:** 22a7868e0b2686a1d3065eae3b78d101667a2723
**Reuse map:** `docs/handoffs/0406-git-cache-check-memory/brief.md` (no `survey.md` or separate map; the brief's Scope section names the objects to extend)
**Handoff-T reviewed:** `docs/handoffs/0406-git-cache-check-memory/handoff-T-green.md`
**Handoff-F reviewed:** `docs/handoffs/0406-git-cache-check-memory/handoff-F.md`
**Verdict:** PASS

The first round's review is this file's previous version.

## Summary

PASS. The four warnings of the first round, three of which are also PR-Agent's three findings on `520afcd`, are fixed.
The round changes comments, docs and tests only, so the first round's answer stands: F extended `check` and
`check_pack` and built no parallel path. The work matches the issue and its two deciding comments. No new finding.

One thing is still open and is not in this diff: CI's Rust job failed on the pushed head (see Advisory notes).

## T precondition

Confirmed: T-green reports no blocking issues (21 Git cache unit tests and 80 integration tests on a real tmpfs, fmt
and workspace clippy clean). As this role requires, I did not run them again.

## Findings

None.

The first round's warnings, as checked in this one:

| Earlier finding | State | How checked |
|---|---|---|
| 1, stale time bound at `LEFTOVER_AFTER` (`maintenance.rs`) | Fixed | The comment says four half hours. That matches `CHECK_TIMEOUT` for each of the two steps, in memory and again on disk; the six-hour limit still holds. |
| 2, docs overclaim on leftovers (PR-Agent "Doc overclaim") | Fixed | `docs/fleet-agent.md` now says removal happens at a start with the Git cache on, and that with the cache off the copy stays until a reboot. That is what `git_cache::start` does. |
| 3, no test of the sweep with the amount at 0 (PR-Agent "Untested behaviour") | Fixed | `a_copy_a_killed_agent_left_in_memory_is_removed_with_the_amount_at_0` shares its body with test 7. T-green moved `remove_leftovers` inside the `if`, and only this test failed. |
| 4, silent pass on cgroup v1 (PR-Agent "Silent test pass") | Fixed | `the_machines_available_memory_can_be_read` writes a `SKIPPED` line naming cgroup v1. It now skips only when the v1 `memory` controller is listed, so another unreadable limit fails the test. |

## Spec compliance

| Requirement | Compliant | How checked |
|---|---|---|
| Choice between the approaches written down with its reason | YES | Issue comment 1, linked from the PR body. |
| Same pack, `index-pack`, `fsck`, results | YES | The disk path runs the same commands; in memory only `git init --template=` differs. |
| Fixed amount per host, off by default | YES | `GRIDOPS_AGENT_GIT_CACHE_CHECK_MEMORY_MB`, default 0. |
| Proven tmpfs, private, fresh, not reachable from job containers | YES | `statfs` magic before each copy; random name, mode 0700, create fails if it exists; nothing mounts `/dev/shm`. |
| Pack and index held within the amount, shared across checks, no waiting | YES | One reservation under one lock; `pass` stops before a byte over. |
| Memory really free; an agent memory limit | YES | Available memory, under any cgroup limit, must cover the reservations plus 1 GiB; documented. |
| Out of room never marks a mirror broken or starts a rebuild | YES | `NoRoom`, and any failure naming no missing object, run again on disk; only that result is recorded. |
| Incomplete pack from a whole mirror still fails | YES | Test 2. |
| Memory freed before the disk check, on cancel and on timeout | YES | The copy is dropped before the disk path; `Drop` covers a dropped future. |
| Leftovers removed at start | YES | Test 7 and its new amount-0 variant. |
| Required tests 1 to 8, real git on a real tmpfs | YES | Present in `tests/git_cache.rs`. |
| Those tests required in CI | Wired, not yet run | `ci.yml` sets `GRIDOPS_TEST_REQUIRE_TMPFS`, but the one CI run so far stopped before the host agent's tests. |
| Existing tests of the check pass unchanged | YES | Only harness lines differ: one import, the recording `git` script and `Fixture::restart`. |
| Docs and CHANGELOG | YES | Read against the code. |
| Disk writes per check on a CI host, before and after | NOT YET | Needs an installation. The PR says `Refs #406`. |

## Quality audit

| Area | Result | Notes |
|------|--------|-------|
| API consistency | PASS | The setting's reader and the `Config` methods follow their neighbours. |
| Error handling | PASS | Every refusal is logged with its reason and falls back to disk. |
| UI/UX match to spec | N/A | No UI. |
| Accessibility | N/A | No UI. |
| Architecture gate | PASS | No drift and no duplication. The first round's one drift warning is fixed. |
| Code organization | PASS | This round adds no production code. |
| Security | PASS | Unchanged. No host name or home path in the branch's added lines or commit messages. |
| Performance | PASS | Unchanged. |
| Visual regression | N/A | No UI. |
| Naming consistency | PASS | The new test and helper names follow the file's. |
| Test quality (`testing/test-quality.md` section 7) | PASS | The new test names one behaviour and fails alone for its own reason. Nothing to delete or merge. |

## Visual diff results (visual / web projects only)

N/A: `uiSurface: false`.

## Scope check

The round did what the four findings called for and nothing more. `origin/master` (e8c6f12) is merged and is the
remote's head at the time of this review. The one under-delivery is the host measurement, which cannot be made before
installing.

## Advisory notes

- **CI failed on the pushed head `520afcd`** (run 51285877561, "Rust format, lint, and tests"). The one failure is
  `classifying_inside_a_gitlab_write_transaction_holds_the_lock_briefly` in `gridops-core`: the write lock was held
  52, 56 and 59 ms against a limit of 50 ms. This branch changes nothing in `gridops-core`, and CI passed on
  `origin/master` at e8c6f12, so it looks like a timing failure on a busy runner. Cargo stopped there, so the host
  agent's tests, and with them the tmpfs requirement, have not yet run in CI. After the push, check that they ran and
  did not skip. If the same test fails again, report it to the operator; a change to it is outside this issue.
- PR-Agent's three findings still need their answers in a comment on the PR: the table above has them.
- The sweep removes only the copies of a cache with the same root. A leftover from before the root was changed stays
  until a reboot.
- The brief asks for a `Co-Authored-By` trailer on commit messages. The merge commit has one; the phase commits do not,
  so the squash message is the place to make sure of it.
- `a_directory_that_is_not_on_a_memory_file_system_is_not_used` needs cargo's target directory on a disk. Where it is
  on a tmpfs, the test fails and says why.
- Where cgroup v1 limits memory, the start-up line still says checks use the memory, though each then goes to disk and
  logs why.
