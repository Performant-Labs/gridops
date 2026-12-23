# Handoff-R: Phase 8 - Start the oldest waiting run first, with runners registered for one run  (combined review)

**Date:** 2026-12-23
**Branch:** issue-409-oldest-run-first
**Issue:** #409
**Diff base:** 872975e3668911fe442d4bf52941f63bb9e7f6f6 (merge base with `master`; this run's own change starts at 434c07a)   **Diff head:** 293d217e802aa372e92edd61ddf37701b7cd9e73
**Reuse map:** `docs/handoffs/0409-oldest-run-first/brief.md` ("Behaviour", "Code to read", "Fresh run")
**Handoff-T reviewed:** `docs/handoffs/0409-oldest-run-first/handoff-T-green.md`
**Handoff-F reviewed:** `docs/handoffs/0409-oldest-run-first/handoff-F.md`
**Verdict:** REWORK

Review of the fresh run. The handoff-R of the earlier run is in the git history.

## Summary

F extended the objects the brief names and built no parallel path: the B1 test is `pool_room!` with its busy term
taken out, and the warm runner still goes through `make_room`. B1 holds, and so does M1 for a full built-in Mac and no
Mac machine.

One blocking fault, new in this round. To fix M1, F defers the removal of the warm runner until the built-in host has
admitted the next start. When that next start is an older plain job that goes to a **fleet machine**, nothing on its way
looks at the deferral. The machine insert is refused by the full pool, the pass is done with plain starts, and the
**younger run** then takes the place. The older job gets nothing. I reproduced this with whole passes, and the same
probe on the previous production code (434c07a) serves the older job first.

## T precondition

Confirmed: T-green reports PASS with zero blocking issues.

## Findings

| # | Tag | Severity | File:line | Finding | Required change |
|---|---|---|---|---|---|
| 1 | spec | block | `crates/gridops-reconciler/src/per_run.rs:607`, `:465`; `crates/gridops-reconciler/src/main.rs:2823` | **A younger run passes over an older plain job that goes to a fleet machine.** `make_place` answers `OnceAdmitted` for a first start that is plain when the host may admit a run behind it. `has_place` then sets `makes_way` and lets the plain start go. Only `provision_on_host` honours `makes_way`; the machine routes call `fleet::provision`, which finds the pool full, records nothing and answers `NoDemand`. The plain job is marked done and the run behind it gets the warm runner's place. Probe: one pool with Linux on a machine (`machines_first`) and macOS on the built-in host, maximum 2 (one busy runner, one warm macOS runner), a plain Linux job waiting 8 minutes and a per-run macOS job waiting 1 minute. Head: in all 3 passes, no runner for the plain job and one for the run. 434c07a: the plain job's runner, none for the run. By the code, the `HostFirst` fallback to a machine after a refused host start does the same (not probed). This breaks "plain-label jobs and per-run jobs share the pool's room by the same order" and the issue's first "Done when" line | Give up the warm runner before a start that goes to a machine while `makes_way` is set (for example call `make_way` ahead of the machine routes in `provision`), or defer only when the next start itself is one the built-in host is asked for. Keep M1: a full built-in Mac still costs no warm Docker runner. Add a test with an older plain job routed to a machine and a younger host run |
| 2 | spec | warn | `crates/gridops-reconciler/src/main.rs:2916`, `docs/per-run-runners.md:70` | M1 stays open where a platform runs both on a Mac machine and on the built-in Mac and both are full: the warm Docker runner is replaced about once per 10-minute queue timeout, and the run can be placed about 10 minutes late (T-green's probe; not repeated here). The document states the exception. The brief's sequence and required test are the built-in Mac, so this does not block | Follow-up issue (`targets::machine_ready` does not look at room), named in the PR body |
| 3 | spec | warn | `crates/gridops-reconciler/src/per_run.rs:447` | From T-green, by reading: a run request already waiting when a pool loses its last possible place can hold back plain jobs until it expires, up to 10 minutes. It needs a lowered maximum or two places lost meanwhile | Follow-up, or one sentence in the PR body |

## Spec compliance

| Requirement | Compliant | Note |
|---|---|---|
| B1: a run that can never get a place holds back no plain job and costs no warm runner | YES | `to_come` is the brief's formula: the maximum less stuck, out of sight and idle on a machine that can't clean up; busy runners are not subtracted, so R1 stays closed |
| M1: a full built-in Mac costs no warm Docker runner | YES | Built-in only. Finding 2 for a Mac machine beside it |
| One order for plain and per-run jobs; no run starts ahead of an older waiting job | NO | Finding 1 |
| `docs/per-run-runners.md`, the two passages the brief names | YES | Both agree with the code, the stated exception included |
| Migration `0068` byte-identical; no other migration; host agent and protocol unchanged | YES | sha256 `4efc08fc...` matches; no number clash with `master` |
| R1, R2 and the small items of the earlier review | YES | Their tests are unedited and T reports them green |

Label contract, registration paths, the four runner inserts and the clean-up predicate are unchanged in this run and
were reviewed in earlier rounds; I did not re-audit them line by line.

## Quality audit

| Area | Result | Notes |
|------|--------|-------|
| API consistency | N/A | No API change in this run |
| Error handling | PASS | A failed `make_way` releases the admission before the error is returned |
| UI/UX match to spec | N/A | `uiSurface: false` |
| Accessibility | N/A | |
| Architecture gate | PASS | No duplication. `vm_slots`, `settled_spares` and `keep_place` are split out of existing code and reused |
| Code organization | PASS | `makes_way` is a flag that every route of `provision` must honour and only one does; finding 1 is that gap |
| Security | PASS | Nothing in this run touches authorization, input handling or secrets |
| Performance | PASS | One more count in `pool_places`; one manager read of the VM slots for a waiting Tart run |
| Visual regression | N/A | |
| Naming consistency | PASS | |
| Test quality | FAIL | The new tests assert behaviour through whole passes, and T checked that each fails without it. The older-plain-job test covers only a plain job on the built-in host, so finding 1 passes the suite |

## Scope check

The scope is the brief's. F also applies the M1 rule to a full Docker host with a warm macOS runner, which its handoff
states. No over-delivery beyond that.

## Rework (REWORK only)

Rework kind: production
Files:
- crates/gridops-reconciler/src/main.rs
- crates/gridops-reconciler/src/per_run.rs
- crates/gridops-reconciler/src/per_run_runner_tests/place_kept.rs

## Advisory notes

- `master` has moved (through #428). A trial merge of the diff head with `origin/master` conflicts in `CHANGELOG.md`,
  `crates/gridops-api/src/resources.rs`, `resources/pool_deletion.rs` and other files, so the branch needs `master`
  merged before its pull request can merge. The brief's note that the diff also shows #402's commits then changes.
- To reproduce finding 1: start from `warm_fleet(0, 2, 0)`, give `pool-gh` the providers `docker` and `tart` and the
  placement `machines_first`; make the warm macOS runner by one pass for a plain macOS job with the fleet profile
  disabled, cancel that job, then enable the profile and set minimum and desired count to 2. Add the busy runner
  `at-work`, the two jobs and run the passes.
- I did not rerun the suite; T's results stand. The probe ran on a scratch copy of the tree, removed afterwards; I then
  cleaned `gridops-core` and `gridops-reconciler` in the run's target folder, so the next build compiles them again.
