# Handoff-F: Phase 6 - Start the oldest waiting run first, with runners registered for one run

**Date:** 2026-12-23
**Branch:** issue-409-oldest-run-first
**Issue:** #409

**Round 7, after T's BLOCK.** All 8 failing tests pass, unedited, and nothing else broke. R1, R2, the paused machine, S1
and S5 are closed. The paused-machine fix alone would have made a run wait without limit, so I added a rule for it that
**has no test yet** (see "Design decisions").

| T's finding | What changed |
|---|---|
| R1. The kept place goes to a plain runner | While a run waits for a place, a plain runner behind it starts only where another place is left. Plain requests behind the run that would take its place are withdrawn as soon as it waits |
| R2. Below zero, no warm runner goes | A pool that is above its maximum only because of stuck runners gives up warm runners for the run, one at a time |
| Paused machine | A runner is given up only if its machine also has live work authority |
| S1. Three plain requests wait | While a run waits, for a place or with its request queued, a platform has at most one new plain request waiting |
| S5. A deferral is lost | An error in a later start ends the loop, and the deferral is recorded before the error is returned |
| Documentation | `docs/per-run-runners.md` says all of this |

## What was done

- `crates/gridops-core/src/per_run.rs`: two macros for a machine without work authority; `on_a_machine_out_of_reach!` asks for it too.
- `crates/gridops-core/src/autoscaling.rs`: `PoolPlaces` also counts stuck runners and plain requests, with two small methods; `pool_room!` has the paused-machine rule.
- `crates/gridops-reconciler/src/per_run.rs`: `has_place` rewritten; `wait_for_place` and `platforms_asked` are new.
- `crates/gridops-reconciler/src/main.rs`: `start_next` (one start of the pass, moved out of the loop), the S1 choice of platform in `provision`, the S5 recording, and `platform_placement` for code that was there twice.
- `docs/per-run-runners.md`.

## Design decisions

**A paused machine's idle plain runner leaves no room for a run (new, not in the review).** Once such a runner is no
longer given up, a pool of one place on a paused machine keeps the run's job and never has a place for it. A paused
machine sends heartbeats, so the ten-minute clock never starts. `pool_room!` therefore leaves out plain runners without a
job on a machine that is heard from but has no work authority, at once. In a throwaway test the other pool served the
job in the first pass; with the clause switched off, no pool did in four passes.

**How many places are left behind a run** is counted in one place, `PoolPlaces::left_behind_runs`: free places, plus those
coming back, less those kept for runs, less the plain requests that already wait. This is the review's rule. It also
covers a case the review accepted: a plain request queued just before a run arrives no longer takes its place.
Only as many requests are withdrawn as would take a place from the run, so other plain requests stay.

**S1 moves on to another platform.** Just refusing the second request would stop plain starts for the whole pass, and a
full machine would hold back the plain jobs of another platform. `provision` therefore looks for another platform that is
behind, and starts nothing if there is none.

**S5: a failure keeps its own pause.** If the failed start was counted, the pool stays in `backoff` or `blocked`, and only
the "waiting" event is written. Otherwise the wait is recorded in full.

## Reuse / extend-vs-new

Extended: `PoolPlaces`, `pool_room!`, `on_a_machine_out_of_reach!`, `has_place`, `give_way`, `record_pool_wait`. The new
functions split existing ones or read what no function read before.

## Architecture notes for A

- `PoolPlaces` (public in `gridops-core`) has two more fields and two methods. Three new exported macros.
- No migration, and no change in the host agent, its protocol, admission, the retry or the API.
- Pools without per-run runners: no new rule applies. A plain start costs one or two more reads.

## Deviations from spec / wireframe

The paused-machine rule is stricter than the table in `silent-rule.md`, which lets an idle runner leave room for ten
minutes. Those ten minutes are counted from the last heartbeat, which a paused machine keeps sending.

## Tier 1 self-check (incl. tests now GREEN)

```
cargo test -p gridops-core -p gridops-reconciler -p gridops-api --locked --no-fail-fast
    exit 0: 1383 passed, 0 failed, 8 ignored
cargo fmt --all -- --check        clean
cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl   clean
local-run.py order cancelled restart missed off   exit 0: 22 runners, 0 problems
```

Throwaway tests in a scratch copy, since removed, all pass: the paused machine; a second platform under S1; and 12 passes
with a run waiting in a full pool, which from the second pass on write no new event, audit entry, runner or request. The
query plans of the new reads use the index on status and pool.

**Not run:** the `lost` scenario, the other crates' tests, the web job, `redocly lint`.

## Evidence appendix

`docs/handoffs/0409-oldest-run-first/evidence.md`: line numbers are current, four facts are new.

## Tests that look wrong (for T)

None. Behaviour of this round that has **no committed test**:

1. A run whose pool has its only place on a paused machine goes to another pool.
2. While a run waits, a platform that has its plain request does not stop a plain job of another platform.
3. A run that waits in a full pool writes nothing new, pass after pass, also with younger plain jobs waiting.
4. S5 where the later error is not a counted failure.

## Known issues

- While a run's request waits for a full machine, plain starts that would replace a stuck plain runner on the built-in host also wait. Without a waiting run they start as on master.
- From earlier rounds, still true: the built-in Mac has no ten-minute limit; a plain start that is refused stops the pool's other plain starts for that pass; the Queued jobs hint is wrong for a job only a manual pool matches; mixed system labels under one run label can strand a job; `PUT` refuses the empty `repositoryIds` that `GET` returns; the web app has no switch for the setting.

**For the PR body:** as in T's advisory notes. Copy the text and tables from `docs/per-run-runners.md` again, since they
changed.

## Files changed

In this round:

- `crates/gridops-core/src/autoscaling.rs`
- `crates/gridops-core/src/per_run.rs`
- `crates/gridops-reconciler/src/main.rs`
- `crates/gridops-reconciler/src/per_run.rs`
- `docs/per-run-runners.md`

In earlier rounds of #409 only:

- `CHANGELOG.md`
- `crates/gridops-api/src/resources.rs`
- `crates/gridops-api/src/resources/overview_queue.rs`
- `crates/gridops-api/src/webhooks.rs`
- `crates/gridops-core/src/fleet/admission.rs`
- `crates/gridops-core/src/fleet/retry.rs`
- `crates/gridops-core/src/fleet/service.rs`
- `crates/gridops-core/src/fleet/targets.rs`
- `crates/gridops-core/src/lib.rs`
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
