# Handoff-F: Phase 6 - Start the oldest waiting run first, with runners registered for one run

**Date:** 2026-12-23
**Branch:** issue-409-oldest-run-first
**Issue:** #409

**Round 5, after T's BLOCK.** The six faults, the count change, both conditions and the warm-runner rule are in. T's 20
failing tests pass, and I edited no test. T still has one required test to add, and it needs an odd maximum: see "Tests
that look wrong".

| T's table | What changed |
|---|---|
| 1. The desired count is plain runners only | The split of the stored count is gone from the pass. The webhook and the API's `reconcile` and `scale` count plain runners. `reconcile` sets `draining` only for too many plain runners |
| 2. A silent machine | One SQL rule, "a run's runner on the way", leaves out a runner whose machine has said nothing for ten minutes. The count, both inserts, the retry, ownership, a pool's room and the choice of platform use it. Queued requests of a paused pool or of machines offline are withdrawn in the next pass |
| 3. An open circuit | Such a pool is passed over only until its next attempt is due |
| 4. A refused start | Blocks its provider for the rest of the pass; everything else goes on. One deferral is recorded, after the loop |
| 5. Requests no machine can take | A pool has one request waiting per platform for its runs, for the run served next. A later turn's request is withdrawn for an earlier run. Waiting requests take no place |
| 6. A quiet pool | Follows from 1: nothing is lowered and raised again |
| The maximum, two passes at once | Every insert of a new runner checks the pool's maximum: both in the reconciler, and the API's own |
| Warm runner | An idle runner goes only for a waiting job it can't take itself, which a request for its machine would serve |

I did not stop on the scope cap: the brief says to fix the six together.

## What was done

- `crates/gridops-core/src/autoscaling.rs`: a pool's free places (`pool_places`, and the guard for the inserts), the open circuit, and `pool_demand`, which now says which job each waiting request is for.
- `crates/gridops-core/src/per_run.rs`: the rule for a runner on the way, the silent machine, and the read of a pool's waiting requests for runs.
- `crates/gridops-core/src/fleet/targets.rs`: the ten-minute limit, whether a platform takes work, which machines could, and whether an idle runner's place would serve another job. `fleet/admission.rs`: two parsers made visible to it. `lib.rs`: exports.
- `crates/gridops-reconciler/src/main.rs`, `per_run.rs`, `fleet.rs`: the pass, both inserts, who gives way to whom, the clean-up, the eviction.
- `crates/gridops-api/src/resources.rs`, `webhooks.rs`: the count, and the guard in the API's insert.
- `docs/per-run-runners.md`, `docs/fleet-api.md`, `docs/openapi/gridops-v1.json`, `CHANGELOG.md`.

## Design decisions

**The limit is one number.** `QUEUE_TIMEOUT_MILLIS` moved to the core crate. The SQL needs a literal, so a macro holds the
number and the constant is made from it. The SQL reads the clock itself, so no statement got a new bind.

**The guard in the inserts.** A new runner needs a free place: the maximum less all runners in service. A request that only
waits for a machine doesn't count against a run's runner, nor if it is itself for a run; admission refuses it while the
pool is full. Between plain runners it counts, as before. The machine budget needs no new check: a machine's is kept by
admission under the write lock, and the built-in host's by the capacity lease taken before the insert.

**A pass counts the places again before each start.** One start can also place other requests.

**Who gives way.** A waiting request has the turn of the job it is for: the last of its run's covered jobs. It gives way
only to a run with an earlier turn, so two runs can't push each other out. A plain request that no job needs, such as a
replacement for the minimum, gives way to any run. So does a request whose runner is already gone; otherwise that leftover
of #295 would block the platform.

**The deferral with something started.** The design said to record nothing if anything started. The pool then alternates
between `active` and `waiting`, with a new event each time. I record the wait without the pause, so the pool says why
the Mac's run waits and its other platforms go on. A plain pool pauses as before. If several starts are refused, the one in
the Mac's line is kept, since a pause would lose the pool its place there.

**An open circuit waiting for a Mac slot** has no retry time, so it counts as due. Otherwise fault 3 came back for it.

**The warm-runner rule** is a second step after today's query, so it can only lead to fewer removals. A request that waits
only because the machine is still preparing another runner doesn't count: it has its room already. The "way out" was not
needed.

## Reuse / extend-vs-new

Extended: `pool_demand`, the run-count macro, the clean-up, `withdraw_queued`, `make_place` and `make_room`, and the
queue-eligibility check that ownership uses. New are only the small functions and macros named above. `plain_share`,
`store_desired_count` and `record_scale_up` are gone, and `maybe_scale_up` is as it was before #409 except for counting
plain jobs.

## Architecture notes for A

- Public in `gridops-core`: `pool_places`, `QueuedStart`, `RequestedJob`, `targets::{QUEUE_TIMEOUT_MILLIS, platform_eligible, platform_machines, place_serves_another_job}`, `per_run::QUEUED_RUN_STARTS` and five SQL macros. `PoolDemand` lost `plain_queued`, `run_runners` and `wanted_for_runs`, and gained `queued_starts`.
- `ProvisionAttempt::Deferred` names the provider asked; `Refused` is new.
- Migration `0068` is untouched, no migration was added, and nothing in the host agent or its protocol changed.
- The pool's part of the pass is boxed, because its future had grown past clippy's limit.
- `idle_fleet_runner_to_evict` is now test-only, around the read the pass uses. Two existing tests call it.

## Deviations from spec / wireframe

- The deferral, as above.
- "Every start in a machine pool asks `machine_ready` first" became "no waiting request with an earlier turn". The strict form would let a plain replacement hold back a run.
- The API's insert got the guard too. The brief asks for it in the reconciler's inserts, and for the API's `reconcile` and `scale` to keep the maximum. It answers `409` if the last place has just been taken.

## Tier 1 self-check (incl. tests now GREEN)

```
cargo test -p gridops-core -p gridops-reconciler -p gridops-api --locked --no-fail-fast
    exit 0: 1362 passed, 0 failed, 8 ignored
cargo fmt --all -- --check        clean
cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl   clean
local-run.py order cancelled restart missed off   22 runners, 0 problems
```

**Throwaway probes** on a scratch copy, now removed:

| Probe | Result |
|---|---|
| Plain runners only, two passes at once, maximum 3 | 3 runners; **4 without the guard in the insert** |
| The same with maximum 4 | 4, **also without the guard** |
| Full machine, two plain replacements waiting, then a run of three jobs; setting on and off | The run's request comes first and gets the next room. After three passes, 12 more write nothing |
| A warm runner with the machine full, the pool full, or both; a run waits | The warm runner gives way |
| A warm runner and two plain jobs it can take | It stays |
| A request whose runner is gone | Withdrawn; the run asks |
| `EXPLAIN QUERY PLAN` of the new reads and the host insert | Every one searches an index |

**Not run:** the `lost` scenario (12 minutes), the other crates' tests, the web job, `redocly lint`.

## Evidence appendix

`docs/handoffs/0409-oldest-run-first/evidence.md`. Two entries describe changed code now, line numbers are current, and
four facts are new.

## Tests that look wrong (for T)

- **`plain_per_run_and_starting_runners_together_never_exceed_…` no longer tests the insert guard** in its "two passes at once" case. Each pass now counts again before each start, and the barrier makes the two go in pairs, so an even maximum (4) holds without the guard. An odd one doesn't.
- **To add, required by the brief:** two passes at once in a pool with plain runners only. Use an odd maximum there too.

Without a test, checked only by the probes or not at all: a run ahead of a plain replacement; a request whose runner is
gone; the wait recorded without a pause; an open circuit waiting for a Mac slot; the API's `409` at the maximum; the plans
of `QUEUED_RUN_STARTS` and the new count in the inserts.

## Known issues

- **To report, from T:** on a full machine the freed place goes to the first pool's own earlier request, not the other pool's. Left as the brief says; the document says so.
- **The built-in Mac has no ten-minute limit.** While its agent can't be reached, a per-run runner there still counts for its run in every pool. The brief's limit is about machines, and the heartbeat recorded for the built-in host can't tell a silent Mac from a stopped reconciler.
- If the API is down for over ten minutes while the reconciler runs, every machine looks silent, and a run can get one runner too many on the built-in host. The clean-up removes it.
- With one waiting request per platform, a pool with several machines fills those that become free between two passes one at a time, so a run's runner there can start a pass (about 30 s) later than before.
- An idle plain runner still counts as room for a per-run job (the "only if cheap" item). Not done.
- A plain start that is refused stops the pool's other plain starts for that pass, as before #409.
- From earlier rounds, still true: the Queued jobs hint is wrong for a job only a manual pool matches; mixed system labels under one run label can strand a job; with lost webhooks one runner too many can start; `PUT` refuses the empty `repositoryIds` that `GET` returns; the web app has no switch for the setting.

**For the PR body:** copy the switch-on and switch-off steps, the table of ways a job can wait, the rollback and the section
"Changes for every pool" from `docs/per-run-runners.md` again; this round changed them. Also: the desired count's new
meaning, gridops#420, the refusal of the setting on a non-ephemeral pool as a follow-up, one sentence that the freed place
goes to its own pool's earlier request, and that prioritised repositories don't affect the order of runs. The #402 note
goes on top; #409 starts after `158b5c1`.

## Files changed

In this round:

- `CHANGELOG.md`
- `crates/gridops-api/src/resources.rs`
- `crates/gridops-api/src/webhooks.rs`
- `crates/gridops-core/src/autoscaling.rs`
- `crates/gridops-core/src/fleet/admission.rs`
- `crates/gridops-core/src/fleet/targets.rs`
- `crates/gridops-core/src/lib.rs`
- `crates/gridops-core/src/per_run.rs`
- `crates/gridops-reconciler/src/fleet.rs`
- `crates/gridops-reconciler/src/main.rs`
- `crates/gridops-reconciler/src/per_run.rs`
- `docs/fleet-api.md`
- `docs/openapi/gridops-v1.json`
- `docs/per-run-runners.md`

In earlier rounds of #409 only:

- `crates/gridops-api/src/resources/overview_queue.rs`
- `crates/gridops-core/src/fleet/retry.rs`
- `crates/gridops-core/src/fleet/service.rs`
- `crates/gridops-core/src/models.rs`
- `crates/gridops-reconciler/src/builtin_host.rs`
- `crates/gridops-reconciler/src/tart_lane.rs`
- `docs/disaster-recovery.md`
- `docs/fleet-automation.md`
- `docs/handoffs/0409-oldest-run-first/local-run.py`
- `migrations/0068_per_run_runners.sql`

`docs/handoffs/0409-oldest-run-first/brief.md` also shows as changed. That is not mine: it was edited before this round.
