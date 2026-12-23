# Handoff-R: Phase 8 - Start the oldest waiting run first, with runners registered for one run  (combined review)

**Date:** 2026-12-23
**Branch:** issue-409-oldest-run-first
**Issue:** #409
**Diff base:** 158b5c19704bd9e78a9b6666f98508b9fae65282 (where #409 starts)   **Diff head:** ee1c6549ff027db95f10d17f99ffc81589e6844c
**Reuse map:** `docs/handoffs/0409-oldest-run-first/brief.md` (the code map in "Behaviour" and "Code to read")
**Handoff-T reviewed:** `docs/handoffs/0409-oldest-run-first/handoff-T-green.md`
**Handoff-F reviewed:** `docs/handoffs/0409-oldest-run-first/handoff-F.md`
**Verdict:** REWORK

Second review round.

## Summary

Both blocking findings of the first round are fixed. I also ran the four-pool, 20-pass autoscale tests named in the
latest comment on #409 (held on the branch `issue-409-prep`) against this diff head, on a scratch copy: both pass.
F extended the objects the brief named and built no parallel path.

One blocking fault is left, in the same pass code. The list of runners to start is cut to the pool's free places
before the starts are tried, so a start that cannot be made (`NoDemand`) still uses a place. One run that the pool
cannot serve for now stops every younger job behind it, plain ones too, with the setting on or off. A plain job in
the same position is served as before, so this is a regression a single per-run job can cause.

The third insert (the API's `provision`) is as the operator asked: unchanged but for a comment, no run id, the
pool's plain labels, the `WHERE EXISTS` guard and the 409, with a test.

## T precondition

Confirmed: the third T-green round reports zero blocking issues.

## Findings

| # | Tag | Severity | File:line | Finding | Required change |
|---|---|---|---|---|---|
| 1 | spec | block | `crates/gridops-reconciler/src/main.rs:1185`, `:1268` | **A start that cannot be made uses up a place, and the jobs behind it starve.** `starts.truncate(room + made)` cuts the list first; a `NoDemand` then only skips that purpose. Probe: a `docker`+`tart` pool, `max_count` 1, the Tart agent out of reach, an older per-run job that needs macOS and a younger Linux job. No runner is started for the Linux job, whether it is per-run (setting on or off) or plain. With a plain macOS job in place of the per-run one, the Linux runner starts. The code says the pool's other jobs go on (`main.rs:2830`), and the brief that neither kind starves the other and no job waits for ever. The same pool with `min_count` 1 and `max_count` 1: `make_room` removes the warm plain runner for the run that cannot start, and passes 1 to 4 end with no runner. By the code, `run_profile` returning `None` for a pool with a machines platform behaves the same (not probed) | Do not cut the list up front: stop once `room + made` runners have been started, so that a `NoDemand` leaves its place to the next purpose. Make room only for a run this pool can start now, so that a warm runner is not removed again and again. Add the tests |
| 2 | spec | warn | `crates/gridops-core/src/per_run.rs:181`, `:284` | The plain idle check does not name the open-job index. With statistics that make that index look as large as the table, `SETTLED_RUNNERS` plans `SCAN taken` on `workflow_jobs` (the plan test from `issue-409-prep`, run here, fails on this). GridOps runs no `ANALYZE`, and without statistics the plan is right | The fix is on `issue-409-prep` (52d2ff9, `INDEXED BY` and a plan test): take it with this rework or keep it there |
| 3 | spec | warn | `crates/gridops-reconciler/src/per_run_runner_tests.rs:1027` | The autoscale test covers one kind of pool over six passes. The latest comment on #409 asks for four kinds over 20 passes and for a real rise recorded once. Those tests are on `issue-409-prep` and pass on this code | Make sure they are in the branch that becomes the pull request |

## Spec compliance

| Requirement | Compliant | Note |
|---|---|---|
| Label contract: last `--run-`, own run id, one parser, SQL and Rust on one table | YES | |
| Runner registered with the per-run label only, on every path | YES | |
| Setting off serves per-run jobs; no per-run labels means behaviour as before | PARTLY | Without per-run labels, as before. A waiting per-run job can stop plain jobs (finding 1) |
| Order: merge queue by event, priority window, then age; one order for plain and per-run | PARTLY | The order holds; a place is held for a start that cannot be made (finding 1) |
| Plain and per-run jobs share the room, neither starves; no job waits for ever for its label | NO | Finding 1 |
| Count per run across pools, hosts and passes, in the insert statement; #402 guard | YES | |
| The third insert (API) and the fourth (retry) | YES | |
| Clean-up never removes a connecting or job-holding runner | YES | |
| Each pool keeps its maximum; `max_count = 0` starts nothing | YES | First round's finding 1, fixed and tested |
| A full pool records no autoscale pass after pass | YES | First round's finding 2; four kinds of pool, 20 passes |
| #405 left out; per-run runners excluded from today's eviction | YES | |
| Migration adds columns and an index only; plan tests | YES | Finding 2 is hardening. No number clash with `master` |
| Document with switch-on, switch-off, waiting table, rollback; CHANGELOG | YES | First round's findings 3 and 4 are now said in the document |

## Quality audit

| Area | Result | Notes |
|---|---|---|
| API consistency | PASS | `reconcile` now leaves per-run runners out of the count it fills; `scale` is documented |
| Error handling | FAIL | Finding 1: a start that cannot be made is not passed over |
| UI/UX match to spec | N/A | `uiSurface: false` |
| Accessibility | N/A | |
| Architecture gate | PASS | No duplication and no drift found. The two forms of the idle check are one macro |
| Code organization | PASS | |
| Security | PASS | A job can name only its own run; the merge queue tier reads the event |
| Performance | PASS | Finding 2 is a warning |
| Visual regression | N/A | |
| Naming consistency | PASS | |
| Test quality | PASS | Behaviour-level tests on real database files. No test has a start that cannot be made in a pool short of room (finding 1) |

## Scope check

The scope is the brief's. `master` has moved: #402 is merged there (#411, with commits later than `158b5c1`), as are
#403 and #407. This branch needs `master` merged before its pull request; `issue-409-prep` holds such a merge. The
brief's note that the diff also shows #402's commits then changes.

## Rework (REWORK only)

Rework kind: production
Files:
- crates/gridops-reconciler/src/main.rs
- crates/gridops-reconciler/src/per_run_runner_tests.rs

## Advisory notes

- A prototype of the change to `main.rs` (a count of places left in the start loop, in place of the truncate) passed
  all 230 reconciler tests of the scratch copy and served the Linux job in each probe. It did not change `make_room`,
  so the warm runner came back on the next pass but would be removed again once past the grace period (from the code).
- `plain_share` can drop warm plain runners above those in service early, never below the minimum (known to F and T).
- I did not rerun the whole suite; T's results stand. The probes ran on a copy of the tree, removed afterwards; I then
  cleaned the workspace crates' build output in the run's target directory, so the next build compiles them again.
