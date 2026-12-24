# Handoff-T-green: Phase 7 - Start the oldest waiting run first, with runners registered for one run

**Date:** 2026-12-23
**Branch:** issue-409-oldest-run-first
**Issue:** #409
**Handoff-F reviewed:** `docs/handoffs/0409-oldest-run-first/handoff-F.md` (fresh run, round 2)
**Handoff-T-red:** `docs/handoffs/0409-oldest-run-first/handoff-T-red.md`

**Verdict: PASS.** R's blocking finding is fixed and now has a committed test. No production code changed in this stage.
No UI surface. One limit of M1 is still open (first under "Advisory notes"): read it before merging.

## GREEN confirmation

| Run | Result |
|---|---|
| `sh scripts/check-temp-leaks.sh cargo test --workspace --locked --no-fail-fast` | exit 0: 1849 passed, 0 failed, 11 ignored; no entries left in the temporary folder |
| `python3 -I docs/handoffs/0409-oldest-run-first/local-run.py <api> <reconciler> order cancelled restart missed off` | 22 runners, 0 problems |

The workspace run had a short temporary folder. With the run's own, the Unix socket tests of `gridops-manager` fail on
the path length, as in the last round. F's commands give the same results.

## Test added

`an_older_plain_job_for_a_machine_goes_before_a_younger_run` (`per_run_runner_tests/place_kept.rs`): whole passes on a
real database file, since the fault lies between the place count, the warm runner and the choice of machine or built-in
host. A full pool of two, one place busy and one held by a warm macOS runner; a plain Linux job waits 8 minutes, a macOS
run 1 minute.

| Case | Who gets the place |
|---|---|
| `machines_first`, machine has room | plain job, on the machine |
| The same, built-in host without Docker | plain job, on the machine |
| `host_first`, Docker host refuses | plain job, on the machine |
| Machine full, built-in host has Docker | plain job, on the built-in host |
| Machine full, built-in host without Docker | the run |
| Machine silent, built-in host without Docker | the run |

In each case exactly one warm runner goes.

**It pins the behaviour.** In a scratch copy, since removed:

- With `main.rs` and `per_run.rs` of `359523a`, the first four cases give the place to the run. The last two hold there
  too, as expected.
- With `make_way_on_machines` giving up any warm runner, full machine or not, the fourth case fails.

The three crates were cleaned in the shared target folder before the full run.

## Tier 1 results

| Check | Command | Result |
|---|---|---|
| Tests | the table above | PASS |
| Format | `cargo fmt --all -- --check` | PASS |
| Lint | `cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` | PASS |
| OpenAPI file parses | `jq -e . docs/openapi/gridops-v1.json` | PASS |
| Server starts, API smoke | the real run above | PASS |

**Not run:** the `lost` scenario of the real run, the web job (no web file is changed by #409; no `node_modules` here)
and `redocly lint`.

## Tier 2 results

| Check | Result |
|---|---|
| A test for R's finding 1 and for the four cases F listed | PASS |
| The routing in `provision`: every machine route asks `make_way_on_machines` first | PASS |
| `docs/per-run-runners.md`, the new paragraph on the older plain job, agrees with the tested cases | PASS |
| Migration `0068` has the sha256 the brief gives; no other migration; host agent unchanged | PASS |
| Type safety and error paths in the changed code | PASS (clippy; a start with no place releases its admission) |

## Acceptance criteria status

| Criterion | Status |
|---|---|
| One order for plain and per-run jobs; no run starts ahead of an older waiting job that can start | PASS: the new test, `an_older_plain_job_goes_first_when_a_warm_runner_makes_way`, earlier order tests |
| B1: a run that can never get a place holds back no plain job and costs no warm runner | PASS: the three B1 tests |
| M1: a full built-in Mac costs no warm Docker runner | PASS: `a_warm_runner_stays_while_every_slot_of_the_mac_is_taken` |
| Merge queue and window, label contract, count per run, #402's guard, pool maximum with two passes | PASS: earlier tests |
| No job waits for ever | PASS in the cases tested |
| Measurement on real runs | Not testable before a deploy |

## Blocking issues

None.

## Advisory notes

- **M1 is still open where a platform runs on a Mac machine and on the built-in Mac and both are full** (R's finding 2):
  the warm Docker runner is replaced about once per 10-minute queue timeout, and the run can be placed about 10 minutes
  late. It is outside the brief's sequence. Name it in the PR body and file a follow-up issue
  (`targets::machine_ready` does not look at room).
- **R's finding 3: don't put "up to 10 minutes" in the PR body.** F's reading holds. The room `clean_up` asks for
  (`pool_room!` for a run) is `pool_places_to_come!` less the busy runners, so it is 0 or less whenever no place can
  come free, and the waiting run request is withdrawn at the next pass. By reading; not tested.
- F's note that the warm runner goes before the older plain job is looked at, when the run behind is for a machine:
  by reading it does no harm. A plain request that waits for a machine holds no place against a run, so the run still
  gets the place.
- **Not tested:** `make_way` giving up no second warm runner while a place is coming back, and a warm runner on the full
  machine itself for a plain start. Both need a warm runner that can't take a waiting plain job which goes to a machine,
  so a pool with more platforms than any fixture here has. The guard only ever removes fewer runners.
- By R and F, not rechecked here: the branch conflicts with `master`, so `master` must be merged before the PR can merge.
- For the PR body, from earlier rounds: the warm-runner item went to #405; S2 and S3 as existing behaviour; #420, #421
  and #422; one sentence that the freed place goes to its own pool's earlier request. Copy the text of
  `docs/per-run-runners.md` again.
- `evidence.md`: two entries added.
