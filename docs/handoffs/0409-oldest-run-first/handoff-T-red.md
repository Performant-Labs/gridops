# Handoff-T-red: Phase 4 - Start the oldest waiting run first, with runners registered for one run

**Date:** 2026-12-23
**Branch:** issue-409-oldest-run-first
**Brief / wireframe reviewed:** `docs/handoffs/0409-oldest-run-first/brief.md`, section "Fresh run"; the independent
review of `235bfe0`; no wireframe (uiSurface false)

**The RED is valid.** Four new tests fail on `235bfe0`, each on its own assertion: three for B1, one for M1. The other
273 reconciler tests pass. No production code changed. The earlier run's version of this file is in the git history
(`eaac704`).

## A precondition

N/A. The run is `single-review`, which skips the plan review (A), so there is no `handoff-A.md`.

## The review's claims, checked against the code

- **B1 holds**, both sequences, at maximum 1 and 2. A run that no pool has room for falls to its first candidate
  (`assign_queued_jobs`), and neither `wait_for_place` nor `full_for_a_run` asks whether a place can come free.
- **M1 holds.** `run_start` asks only whether another Tart start runs, not whether a VM slot is free.

## Tests authored

All are integration tests in `crates/gridops-reconciler/src/per_run_runner_tests/`: whole passes on a real database
file. That is the cheapest tier that shows it, since the fault lies between job ownership, the place count and the pass
loop.

| Test | Item | Pins |
|---|---|---|
| `a_run_that_can_never_get_a_place_holds_back_no_plain_job` (`place_kept.rs`) | B1, plain job | All places stuck on a dead machine, maximum 1 and 2, an older run waits: the younger plain job still starts on the built-in host |
| `a_place_behind_a_machine_that_cannot_clean_up_holds_back_no_plain_job` (`place_kept.rs`) | B1, the rest of the rule | Maximum 2: one stuck runner, and one idle plain runner whose machine is silent or paused. A fix that counts only stuck runners fails here |
| `a_run_that_can_never_get_a_place_costs_no_warm_runner` (`place_kept.rs`) | B1, warm runner | The other pool for the label is full, maximum 1 and 2: the same warm runner stays through three overflows, and the other pool serves the run once it has room |
| `a_warm_runner_stays_while_every_slot_of_the_mac_is_taken` (`blocked_starts.rs`) | M1 | The warm Docker runner stays for 6 passes, 18 minutes; once a slot is free the run gets the place |

The second test is not in the brief's list. The brief states the rule with all three kinds of holder, and its listed
tests use only stuck ones.

**Stand-in changed** (`crates/gridops-reconciler/src/start_tests.rs`): `GET /v1/vm-slots` said "0 in use, 0 free"
whatever admission answered. It now reports all slots taken while Tart admissions are refused, and 2 free otherwise. A
fix may therefore ask either one.

## RED confirmation

`cargo test -p gridops-reconciler --locked --no-fail-fast`: **273 passed, 4 failed.**

```
a_run_that_can_never_get_a_place_holds_back_no_plain_job
    maximum 1, all stuck, a run waits: true: 0 plain runners started
    maximum 2, all stuck, a run waits: true: 0 plain runners started
a_place_behind_a_machine_that_cannot_clean_up_holds_back_no_plain_job
    the machine paused: false, a run waits: true: 0 plain runners started
    the machine paused: true, a run waits: true: 0 plain runners started
a_run_that_can_never_get_a_place_costs_no_warm_runner
    maximum 1, all stuck: the warm runner went, and 1 runners were started to keep one
    maximum 2, all stuck: the warm runner went, and 1 runners were started to keep one
a_warm_runner_stays_while_every_slot_of_the_mac_is_taken
    assertion `left == right` failed: pass 1: (warm runners in service, Docker runners started so far)
      left: (0, 1)
     right: (1, 1)
```

**Why these are the right reasons.** The first two tests run every case without the run as well, and those controls
pass: the waiting run alone stops the plain start. The third checks in each overflow that the run did fall to the pool
without a place. The fourth checks first that the warm runner is there.

**They can be met.** A rough throwaway fix in a scratch copy passed all four, with every other per-run and start test
(81 passed). It is no design and was deleted. The worktree was rebuilt and run after it.

`cargo fmt --all -- --check` and clippy on the reconciler, all targets, are clean. **Not run:** the core and API tests,
since nothing there changed.

## For F: where to take care

- **B1.** Don't use `pool_room_for_runs > 0` as the test. It also subtracts busy runners, which do come free, and would
  reopen R1; `younger_plain_jobs_do_not_take_the_place_an_older_run_waits_for` guards that.
- **M1, the Mac's line.** A pool that skips a whole pass loses its place in the manager's line for a VM slot
  (`crates/gridops-manager/src/vm_slots.rs:79-81`). If the fix only looks at the free slots and stops asking for
  admission, other pools' macOS jobs can keep going first. No test pins this, because the brief doesn't ask for it. Say
  in `handoff-F.md` what your fix does here.
- **Documentation.** Lines 66 and 82 of `docs/per-run-runners.md` must be true afterwards.
- Migration `0068` still has the sha256 the brief gives.

## Left for the later test stage

As the brief says: the four cases without a test in the last `handoff-F.md` (the paused-machine room rule is required),
and the check of `235bfe0` itself.

## Ready for F

Confirmed: the RED is valid; F may implement against these tests.
