# Handoff-T-green: Phase 7 - Start the oldest waiting run first, with runners registered for one run

**Date:** 2026-12-23
**Branch:** issue-409-oldest-run-first
**Issue:** #409
**Handoff-F reviewed:** `docs/handoffs/0409-oldest-run-first/handoff-F.md` (fresh run, round 1)
**Handoff-T-red:** `docs/handoffs/0409-oldest-run-first/handoff-T-red.md`

**Verdict: PASS.** B1 and M1 hold, and so does `235bfe0`, which no test stage had checked. The behaviours that had no
committed test now have one. No production code changed in this stage. No UI surface. One limit of M1 is left, listed
first under "Advisory notes": read it before merging.

## GREEN confirmation

T's four failing tests pass, unedited.

| Run | Result |
|---|---|
| `sh scripts/check-temp-leaks.sh cargo test --workspace --locked --no-fail-fast`, before this stage's new tests | 1825 passed, 14 failed, 11 ignored |
| `cargo test -p gridops-manager --locked --no-fail-fast`, with a short temp folder | 117 passed |
| `cargo test -p gridops-reconciler --locked --no-fail-fast`, final tests | 286 passed, 0 failed |

The 14 failures are all in `gridops-manager`, which this branch does not change, and all say `path must be shorter than
SUN_LEN`: the run's temp folder plus the leak check's own is too long for a Unix socket. Core and API passed in the
workspace run; only reconciler test files changed after it. The leak check itself gave no verdict, since the command it
wraps failed.

**The tests pin behaviour.** Each new test was run in a scratch copy with its behaviour taken out, and each failed. Two
did not at first (the paused machine and the warm runner on a machine); their setups were too weak and are fixed.

## Tests added

All in `crates/gridops-reconciler/src/per_run_runner_tests/place_kept.rs`: whole passes on a real database file. All
pass on F's code.

| Test | Pins | Fails when |
|---|---|---|
| `a_run_leaves_a_pool_whose_only_place_is_on_a_paused_machine` | The paused-machine room rule (required by the brief) | A run keeps the place of a runner on a paused machine |
| `a_waiting_plain_request_stops_no_other_platform` | S1, the second platform | One waiting request stops all platforms |
| `a_run_that_waits_in_a_full_pool_writes_nothing_new` | Quiet passes while a run waits | A full pool asks the host for the run |
| `an_uncounted_later_error_does_not_lose_the_deferral_of_the_same_pass` | S5, an error that counts against no one | The pass returns at the error |
| `a_warm_runner_that_holds_the_macs_slot_makes_way_for_the_run` | M1: the pool's own VM holds the slot | That runner never makes way |
| `a_full_docker_host_costs_no_warm_macos_runner` | M1 for Docker, and no new events | The warm runner goes before admission |
| `a_warm_machine_runner_makes_way_for_a_run_on_the_built_in_host` | Admission given back, the place kept for the run | Either is left out |
| `an_older_plain_job_goes_first_when_a_warm_runner_makes_way` | An older plain job first; the run next if it is refused | The plain job gets no place |
| `a_run_for_a_full_mac_holds_back_no_younger_plain_job` | A run that can't start holds no place | A full Mac still keeps a place |

**Other test changes:** the stand-in manager (`start_tests.rs`) gained `slot_held_by`, a runner that holds the last VM
slot until its removal is asked for. `written` in `blocked_starts.rs` is now visible to `place_kept.rs`. No assertion of
an earlier test changed.

## Tier 1 results

| Check | Command | Result |
|---|---|---|
| Tests | the table above | PASS |
| Format | `cargo fmt --all -- --check` | PASS |
| Lint | `cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` | PASS |
| OpenAPI file parses | `jq -e . docs/openapi/gridops-v1.json` | PASS |
| Server starts, real run | `local-run.py <api> <reconciler> order cancelled restart missed off` | PASS: 22 runners, 0 problems |

F's commands give the same results here. **Not run:** the `lost` scenario, the web job (no web file differs from
`master`) and `redocly lint`.

## Tier 2 results

| Check | Result |
|---|---|
| A test for B1 and M1, and for each behaviour F listed as untested | PASS |
| The rule for B1 is the brief's: room for runs without counting busy runners | PASS |
| `235bfe0` (R1, R2, paused machine, S1, S5): its tests pass, and the four cases without one now have one | PASS |
| Migration `0068` has the sha256 the brief gives; no other migration; host agent and protocol unchanged | PASS |
| `docs/per-run-runners.md`, the two passages the brief names | PASS |
| Type safety and error paths in the changed code | PASS (clippy; a refused or failed start releases its admission) |

## Acceptance criteria status

| Criterion | Status |
|---|---|
| B1: a run that can never get a place holds back no plain job and costs no warm runner | PASS: the three B1 tests |
| M1: a full built-in Mac costs no warm Docker runner | PASS: `a_warm_runner_stays_while_every_slot_of_the_mac_is_taken` |
| Oldest run first, merge queue and window, label contract, count per run, #402's guard | PASS: earlier tests |
| Pool maximum, also with two passes at once | PASS: earlier tests |
| No job waits for ever | PASS in the cases tested |
| Measurement on real runs | Not testable before a deploy |

## Blocking issues

None.

## Advisory notes

- **M1 is not closed where a platform runs on a Mac machine and on the built-in Mac, and both are full.** A throwaway
  probe, both placements `machines_first` and `host_first`, showed the warm Docker runner replaced once per 10-minute
  queue timeout, for as long as both are full (before the fix for the built-in Mac alone: every 2 to 3 minutes there).
  No job waits for ever: once the machine had room the run was placed, but only when its request had expired, because
  the returned warm runner had taken the pool's place meanwhile (`pool_capacity_exhausted`), so up to about 10 minutes
  late. This is #409's own code, not a fault of `master`. The document says a full machine "counts as able to start the
  runner" but not this cost. It is outside the brief's sequence (built-in only), so it does not block here. Name it in
  the PR body and file a follow-up issue (`targets::machine_ready` does not look at room).
- By reading, not tested: a run request already waiting when a pool loses its last possible place can hold back plain
  jobs until it expires (10 minutes). It needs the maximum to be lowered or two places to be lost meanwhile.
- **Test tooling, not this change:** the workspace command above leaves an `sccache` server whose temp folder is the leak
  check's, which is then deleted, and every later compile through it fails. This stage stopped that server. Builds by
  other sessions on the machine may have failed with `Failed to create temp dir` in the minutes before.
- For the PR body, from earlier rounds: the warm-runner item went to #405; S2 and S3 as existing behaviour; #420, #421
  and #422; one sentence that the freed place goes to its own pool's earlier request.
- `evidence.md`: two entries added.
