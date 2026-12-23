# Handoff-R: Phase 8 - Start the oldest waiting run first, with runners registered for one run  (combined review)

**Date:** 2026-12-23
**Branch:** issue-409-oldest-run-first
**Issue:** #409
**Diff base:** 872975e3668911fe442d4bf52941f63bb9e7f6f6 (merge base with `master`; this run's own change starts at 434c07a)   **Diff head:** 87ac965b816253211d9d8bb499461400267693d8
**Reuse map:** `docs/handoffs/0409-oldest-run-first/brief.md` ("Behaviour", "Code to read", "Fresh run")
**Handoff-T reviewed:** `docs/handoffs/0409-oldest-run-first/handoff-T-green.md`
**Handoff-F reviewed:** `docs/handoffs/0409-oldest-run-first/handoff-F.md`
**Verdict:** PASS

Second review of the fresh run. It reads what changed since the first (head 293d217); the first review is in the git history.

## Summary

The blocking fault of the first review is fixed, and F built no parallel path. The warm runner still goes through
`make_way` and `make_room`; the new `make_way_on_machines` only chooses which warm runners may go, then calls them. Every
route of `provision` that reaches a machine now asks it first: machines only or no built-in host, `machines_first`, and
the `host_first` fallback. So the older plain job gets the place, or, where neither its machines nor the built-in host
can start it, the run behind goes on. With `makes_way` unset the new function answers yes at once, so a pool with no run
waiting takes the same routes as before.

## T precondition

Confirmed: T-green reports PASS with zero blocking issues.

## Findings

| # | Tag | Severity | File:line | Finding | Required change |
|---|---|---|---|---|---|
| 1 | spec | warn | `crates/gridops-reconciler/src/main.rs` (`run_start`), `docs/per-run-runners.md` | M1 stays open where a platform runs both on a Mac machine and on the built-in Mac and both are full: the warm Docker runner is replaced about once per 10-minute queue timeout, and the run can be placed about 10 minutes late. The document states the exception. The brief's sequence and required test are the built-in Mac, so this does not block | Follow-up issue (`targets::machine_ready` does not look at room), named in the PR body |
| 2 | spec | warn | `crates/gridops-reconciler/src/per_run.rs` (`make_way`, `make_way_on_machines`) | Two branches of the fix have no test: `make_way` giving up no second runner while a place is coming back, and a warm runner on a full machine making way for a plain start. T says so. The first only removes fewer runners | Follow-up: a test with a pool that has a third platform |

## Spec compliance

| Requirement | Compliant | Note |
|---|---|---|
| One order for plain and per-run jobs; no run starts ahead of an older waiting job that can start | YES | The first review's finding 1. `an_older_plain_job_for_a_machine_goes_before_a_younger_run` covers six cases by whole passes, `host_first` among them; T saw it fail on the production files of 359523a |
| B1: a run that can never get a place holds back no plain job and costs no warm runner | YES | Unchanged since the first review |
| M1: a full built-in Mac costs no warm Docker runner | YES | Unchanged; finding 1 for a Mac machine beside it |
| A warm runner is not given up for a start no machine can take | YES | With every machine full, only a runner on one of them can go; with none taking work, none goes |
| `docs/per-run-runners.md`, the new paragraph on the older plain job | YES | Agrees with the code. The paragraph above it already covers a warm runner on a full machine |
| Migration `0068` byte-identical; no other migration; host agent and protocol unchanged | YES | sha256 `4efc08fc...` matches |

Two items left open by F and T, checked by reading:

- A warm runner can go for a run before an older plain job for a full or unreachable machine is looked at, and that
  job's request then waits. The request holds no place against a run (`pool_places!` for a run leaves out a plain runner
  whose request is queued), so the run still gets the place. No finding.
- The first review's finding 3 (a waiting run request holding back plain jobs for up to 10 minutes) is withdrawn.
  `clean_up` runs on every pass and withdraws the request once `pool_room_for_runs` is 0 or less. That room is never
  more than `to_come`, so it lasts until the next pass at most. Don't put "up to 10 minutes" in the PR body.

Label contract, registration paths, the four runner inserts and the clean-up predicate are unchanged since the earlier
rounds; I did not re-audit them line by line.

## Quality audit

| Area | Result | Notes |
|------|--------|-------|
| API consistency | N/A | No API change in this round |
| Error handling | PASS | An error from `make_way_on_machines` is returned before any start is recorded |
| UI/UX match to spec | N/A | `uiSurface: false` |
| Accessibility | N/A | |
| Architecture gate | PASS | No drift and no duplication that needs a change |
| Code organization | PASS | The routing for no built-in host is handled once, ahead of the placement match. `makes_way` says in its comment that every route must ask |
| Security | PASS | Nothing here touches authorization, input handling or secrets |
| Performance | PASS | One more read of the platform's machines, only for a start that has no place yet |
| Visual regression | N/A | |
| Naming consistency | PASS | |
| Test quality | PASS | The new test asserts who gets the place and that exactly one warm runner goes, on a real database file, and T checked two mutations against it. Finding 2 |

## Scope check

The change is the fix for the first review's finding 1, its test and one paragraph of documentation. No over-delivery.

## Advisory notes

- **The branch conflicts with `master`** (2c25305): a trial merge reports conflicts in `CHANGELOG.md`,
  `crates/gridops-api/src/resources.rs`, `resources/pool_deletion.rs` and others. `master` has to be merged, and the
  suite run again, before the pull request can merge. The brief's note that the diff also shows #402's commits then
  needs checking.
- PR body: finding 1 and its follow-up; the warm-runner item went to #405; S2 and S3 as existing behaviour; #420, #421
  and #422; the sentence that the freed place goes to its own pool's earlier request; the known limits listed in
  `handoff-F.md`, mixed system labels under one run label among them, since it can leave a job waiting. Copy the text of
  `docs/per-run-runners.md` again.
- I did not rerun the tests or probe this round: the machine sentinel was YELLOW. T's results stand (1849 passed, 0
  failed, 11 ignored).
