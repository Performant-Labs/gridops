# Handoff-F: Phase 6 - Start the oldest waiting run first, with runners registered for one run

**Date:** 2026-12-23
**Branch:** issue-409-oldest-run-first
**Issue:** #409

**Round 6, after T's BLOCK.** The silent-machine rule (section 6 of `silent-rule.md`), B2 and B3 are built. 11 of T's 13
failing tests pass. **Three tests still fail, and I believe each of the three is wrong**: see "Tests that look wrong". I
edited no test.

**Two blockers are open, and I did not fix them.** The separate reviewer read this fix while I was finishing it
(`round6.md`: R1 and R2). I checked both against the code: both are right, and both are in code from this round. The brief
says the next test stage writes their failing tests first and the fix stage after it closes them, so I left them.

| T's finding | What changed |
|---|---|
| 1, 4, 10. Silent machine, unconfirmed start, count agrees with admission | A pool's room has two numbers, for plain jobs and for runs. Places nobody can use for ten minutes take up the second. The free places for a run count every placement not proven gone, as admission does |
| 2. Warm runner out of reach | `SETTLED_RUNNERS` leaves out runners on a machine unheard for 45 s |
| 3, 8. Removed runner, returned machine | The place follows the placement, not the row. The clean-up leaves idle runners of silent machines alone |
| 5. Built-in host | The insert's own guard counts them too, for a plain start only those of per-run runners |
| 6. One place, one warm runner | While a place is coming back no run starts and nothing more is given up |
| 7. No room left | The clean-up withdraws the pool's waiting requests for runs |
| 9. Earlier epoch | One "out of sight" test, silence or an earlier epoch, for the cover, the room and the choice of platform |
| 11. Plan | Read from the partial indexes of migration 0059 |
| 12. B2 | No retry time means the attempt is due, whatever the pool's state |
| 13. B3 | The warm-runner rule is gone: code, docs, CHANGELOG. The three things of trap 11 are kept |

## What was done

- `crates/gridops-core/src/per_run.rs`: the terms of the rule, side by side.
- `crates/gridops-core/src/autoscaling.rs`: `pool_room!` and `pool_places!`, two limits in `assign_queued_jobs`, B2.
- `crates/gridops-core/src/fleet/targets.rs`, `fleet/admission.rs`, `lib.rs`: the warm-runner code out; exports.
- `crates/gridops-reconciler/src/per_run.rs`: `has_place` (new), the clean-up.
- `crates/gridops-reconciler/src/main.rs`: the pass loop, and master's eviction back.
- `docs/per-run-runners.md`: sections 1 to 5 of the rule, the table and the two accepted cases. `CHANGELOG.md`.

## Design decisions

**The room is read once per pool, after the jobs.** It used to be worked out for every pair of job and pool. Placements are
read only when a per-run job waits, or once a runner for a run has existed. My first version always read them, and two
health-page tests failed: their history has 50,000 placements nothing proved gone.

**A pass keeps a place that is coming back for the run that waits for it,** and lets plain starts use what is left. R1 shows
that this count is not strict enough.

**The eviction at the end of the pass** keeps master's rule for plain requests. For a run's request it needs a machine that
could take it, and no other runner on its way out there. It is skipped in a pass that has already given up a warm runner.

## Reuse / extend-vs-new

Extended: `pool_room!`, `pool_places!`, the run-count macro, the clean-up, `make_place`, `make_room`. The new count reads as
`MANAGED_RUNNER_COUNT` does. New: `has_place`, `pool_room_for_runs`, and the macros of the rule.

## Architecture notes for A

- Public in `gridops-core`: added `PoolPlaces`, `pool_room_for_runs` and the macros in `per_run.rs`. `pool_places` returns three numbers and lost its flag. Gone: `RequestedJob`, `QueuedStart::job`, `targets::place_serves_another_job`.
- Migration `0068` is untouched, no migration was added, and nothing in the host agent, its protocol, admission or the retry changed.

## Deviations from spec / wireframe

None from the rule's text. S1 and S5 were optional and are not done.

## Tier 1 self-check (incl. tests now GREEN)

```
cargo test -p gridops-core -p gridops-reconciler -p gridops-api --locked --no-fail-fast
    exit 101: 1371 passed, 3 failed, 8 ignored   (the three below)
cargo fmt --all -- --check        clean
cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl   clean
local-run.py order cancelled restart missed off   exit 0: 22 runners, 0 problems
```

After that test run I changed one comment (`has_place`), and nothing else in the code.

**Not run:** the `lost` scenario, the other crates' tests, the web job, `redocly lint`.

## Evidence appendix

`docs/handoffs/0409-oldest-run-first/evidence.md`: line numbers are current, three facts are new, and one that only the
warm-runner rule needed is gone.

## Tests that look wrong (for T)

I ran a corrected copy of each on the final code, in a scratch copy.

1. **`a_pools_free_places_are_counted_from_the_live_placement_indexes`** (`crates/gridops-core/tests/per_run_places_plan.rs`) stops in its setup: `no such table: github_installations`. It never reached the plan, so it also failed for that reason before this round. The table is `installations`, which needs `target_type` and has no `permissions`. With that insert corrected it passes.
2. **`a_per_run_job_passes_over_a_pool_whose_circuit_is_open`** (`crates/gridops-core/tests/per_run_runners.rs`) contradicts B2. It opens the circuit with no retry time and expects the pool to be passed over, while B2 makes that attempt due. With a retry time in the future it passes.
3. **`a_runner_of_an_earlier_epoch_never_covers_its_run`**, only with a maximum of 5. Raising `epoch` clears the machine's inventory (a trigger of migration 0023), but the test goes on giving it work authority, which the server gives only with a complete inventory. So ownership sees a machine that admission refuses. In the two states that do occur the rule holds:

| Recovered machine | Maximum 5 | Maximum 1 |
|---|---|---|
| No authority yet | the other pool serves the job | the same |
| Inventory delivered | the first pool serves it, on the recovered machine | the other pool serves it |

   In all four the old row is removed.

## Known issues

- **R1 (blocker, open): the place kept for a run can go to a plain runner, again and again.** In `has_place` a plain start asks `places.plain > starting.kept`, and `places.plain` leaves out stuck plain placements. With a maximum of 2, one stuck and one coming back, that is 2 > 1.
- **R2 (blocker, open): below zero no warm runner is given up.** `has_place` makes a place only when the count is exactly 0.
- **A warm runner on a paused machine can be given up for a run.** `SETTLED_RUNNERS` asks for a heartbeat, not for work authority, and a paused machine has the first only. In `round6.md`, small items.
- **`docs/per-run-runners.md` promises more than the code does** until R1 and R2 are closed: that the place is kept for the run, and that a machine that never returns holds up no run elsewhere.
- **The reviewer read an earlier diff.** After it I changed `pool_room!` and where the rooms are read (see the first design decision). No reviewer has seen that.
- S1 and S5 are open.
- From earlier rounds, still true: the built-in Mac has no ten-minute limit; a plain start that is refused stops the pool's other plain starts for that pass; the Queued jobs hint is wrong for a job only a manual pool matches; mixed system labels under one run label can strand a job; `PUT` refuses the empty `repositoryIds` that `GET` returns; the web app has no switch for the setting.

**For the PR body:** the warm-runner item went to #405, so it leaves the section "Changes for every pool". S2 and S3 are
existing behaviour, and #420, #421 and #422 are follow-ups. Copy the table of ways a job can wait from
`docs/per-run-runners.md` again. The rest of the earlier list still holds: the desired count's new meaning, the freed place
going to its own pool's earlier request, and the #402 note on top (#409 starts after `158b5c1`).

## Files changed

In this round:

- `CHANGELOG.md`
- `crates/gridops-core/src/autoscaling.rs`
- `crates/gridops-core/src/fleet/admission.rs`
- `crates/gridops-core/src/fleet/targets.rs`
- `crates/gridops-core/src/lib.rs`
- `crates/gridops-core/src/per_run.rs`
- `crates/gridops-reconciler/src/main.rs`
- `crates/gridops-reconciler/src/per_run.rs`
- `docs/per-run-runners.md`

In earlier rounds of #409 only:

- `crates/gridops-api/src/resources.rs`
- `crates/gridops-api/src/resources/overview_queue.rs`
- `crates/gridops-api/src/webhooks.rs`
- `crates/gridops-core/src/fleet/retry.rs`
- `crates/gridops-core/src/fleet/service.rs`
- `crates/gridops-core/src/models.rs`
- `crates/gridops-reconciler/src/builtin_host.rs`
- `crates/gridops-reconciler/src/fleet.rs`
- `crates/gridops-reconciler/src/tart_lane.rs`
- `docs/disaster-recovery.md`
- `docs/fleet-api.md`
- `docs/fleet-automation.md`
- `docs/handoffs/0409-oldest-run-first/local-run.py`
- `docs/openapi/gridops-v1.json`
- `migrations/0068_per_run_runners.sql`

`docs/handoffs/0409-oldest-run-first/brief.md` also shows as changed. That is not mine: round 6 was added to it while I
worked.
