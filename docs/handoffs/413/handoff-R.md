# Handoff-R: Phase 7 - Git cache gc only when due and quiet (#413), a work folder's memory peak (#418)  (combined review)

**Date:** 2026-12-23
**Branch:** issue-413-gc-and-peak-use
**Issue:** #413 (and #418)
**Diff base:** 73277289bda4781516d471fcfded9f012b98ba57   **Diff head:** 6b6b391
**Reuse map:** `docs/handoffs/413-brief.md` (no separate table; the brief names the objects to extend)
**Handoff-T reviewed:** `docs/handoffs/413/handoff-T-green.md`
**Handoff-F reviewed:** `docs/handoffs/413/handoff-F.md`
**Verdict:** REWORK

## Summary

One `block` finding, a one-line production fix: the read of the peak file opens a link's target, although the brief says a link
is never followed and the function's own comment says it is not.

F extended the objects the brief names: the hourly pass, `activity.rs` and its `JobLines`, the proxy's job path, the dispatcher,
`Folder::log_use` and the runner script builder. It reuses `tree::touch` and `open_regular`. There is no parallel path. The rest
of both parts matches the brief.

## T precondition

Confirmed: T-green reports no blocking issue (host agent: 299 passed, 0 failed, 10 ignored; clippy and fmt clean). This review
ran no build or test.

## Findings

| # | Tag | Severity | File:line | Finding | Required change |
|---|---|---|---|---|---|
| 1 | spec | block | `crates/gridops-host-agent/src/docker/work_in_memory.rs:127` | `memory_peak` gives `open_regular` the link's own metadata without checking its type. `open_regular` opens the path following links and only then rejects it by inode. So a link the job left at `.gridops-memory-peak` makes the agent open any host path as its own user, a device whose open has an effect included. Nothing is read. The brief says "never following a link"; the doc comment at lines 122-124 says the same, which is not so. The crate's own `read_regular` (`src/package_cache/cargo.rs:305-309`) checks `is_file()` before it calls `open_regular`. | Return `None` unless `checked.is_file()`, before `open_regular`. No test changes: the link, folder and pipe cases keep their result. |
| 2 | spec | warn | `crates/gridops-host-agent/src/activity.rs:385-389` | `starts().happened()` sits under the "log each name once" condition, so a persistent runner that picks up a job with the same name as its last one does not start the window. The job's fetch through the cache still does, if it fetches. | Follow-up: record a start for a repeated name too, for instance when the name comes after the earlier job ended. |
| 3 | drift | warn | `crates/gridops-host-agent/src/docker/work_in_memory.rs:47` | `docker` now reaches into `package_cache::cargo` for a general file helper (`composer` already does, inside its own module tree). | Follow-up: move `open_regular` and `O_NONBLOCK` to `src/tree.rs`, the shared seam. |
| 4 | spec | warn | `crates/gridops-host-agent/tests/work_in_memory.rs:1934` | `script_before_418` is a copy of the whole shared-runner setup. Any later edit of `SHARED_RUNNER_ROOT_SETUP`, a comment included, fails this test. It does pin the brief's "byte for byte as before" for this change. | Follow-up: after merge, compare the other runners' scripts with the script made with the setting off, not with a copy. |

## Spec compliance

| Requirement | Compliant | Note |
|---|---|---|
| Leftovers, want-ref drops and eviction stay hourly, eviction in every pass | YES | `upkeep` runs them before any wait |
| Due at 6,700 loose objects or 50 packs, or after 24 h with something to collect | YES | `due`, read under the lock `tidy` holds |
| `gridops-gc` marker: survives a restart, written once when missing, future date counts, zero bytes, renewed only on success | YES | dropped want refs are also remembered, in `gridops-dropped`; the brief left this open |
| `refreshed` / `take_refreshed` removed | YES | |
| Quiet: 5 min window, guard around Prepare and Start, job picked up, job's fetch; in memory, no I/O | YES | see finding 2 |
| 30 min bound from the first wait of the pass, then collect without waiting | YES | |
| No lock while waiting, never queued for, quiet checked again with the lock, busy mirror left and logged at debug | YES | `try_write_owned` only |
| Info line per `gc`: mirror, reason, wait or bound | YES | advisory note 1 |
| Trap only for a runner with its folder in memory; errors ignored; other scripts unchanged | YES | advisory note 2 |
| Peak read once at Cleanup: 64 bytes, digits only, never fails or waits | YES | |
| Peak read never follows a link | NO | finding 1 |
| Log line: both figures, cap, warns over 80% on either, never calls the peak the folder's use, says when it cannot be read | YES | |
| With the setting off nothing changes | YES | |
| Tests the brief lists for A and B; real-Docker test written and compiling | YES | the real-Docker test was not run, as the brief asks |
| `docs/fleet-agent.md` and `CHANGELOG.md` entries | YES | |
| Disk writes over a day and fetch times (#413) | Not in this run | measured after installing; the pull request says `Refs #413` |

## Quality audit

| Area | Result | Notes |
|------|--------|-------|
| API consistency | N/A | no API change |
| Error handling | PASS | a failed `gc` keeps its marker and the pass goes on; Cleanup cannot fail on the peak file |
| UI/UX match to spec | N/A | no UI surface |
| Accessibility | N/A | no UI surface |
| Architecture gate | PASS | no `block` for drift or duplication; finding 3 is a `warn` |
| Code organization | PASS | A and B share no source file; `cargo.rs` changes only a visibility |
| Security | FAIL | finding 1. The exposure is small, since only a runner that shares the Docker socket gets this script, but the fix is one line |
| Performance | PASS | the wait sleeps on a `watch` channel or a timer; only a mirror in use is retried |
| Visual regression | N/A | no UI surface |
| Naming consistency | PASS | `gridops-gc` and `gridops-dropped` follow `gridops-used` |
| Test quality (`<release>/testing/test-quality.md` section 7) | PASS | tests name behaviors and run real git or the stand-in docker; the timed ones have wide margins; finding 4 |

## Scope check

Only the host agent, `docs/fleet-agent.md`, `CHANGELOG.md` and the run's handoffs. No new setting, dependency or schema. Nothing
in the brief's scope is missing apart from finding 1.

## Rework (REWORK only)

Rework kind: production
Files:
- crates/gridops-host-agent/src/docker/work_in_memory.rs

Only finding 1 needs a change. Findings 2 to 4 are follow-ups and are not part of this rework.

## Advisory notes

1. A `gc` taken after the bound is logged "without a quiet moment" even when that moment was quiet.
2. With the `EXIT` trap, bash may take a `SIGTERM` during registration differently (F's known issue, not tested). It touches only
   runners with their folder in memory.
3. A mirror evicted in the same pass stays in the list to collect, so a pass can wait for a quiet moment for a mirror that is
   gone. It collects nothing and holds nothing.
4. The pull request says `Closes #418`, whose acceptance names a real-Docker test. That test has not been run anywhere; run it
   on a machine with Docker.
