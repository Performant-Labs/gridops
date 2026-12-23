# Handoff-F: Phase 6 - Start the oldest waiting run first, with runners registered for one run

**Date:** 2026-12-23
**Branch:** issue-409-oldest-run-first
**Issue:** #409

**Fresh run, first round.** T's four failing tests pass, unedited, and nothing else broke. B1 and M1 are closed. Five
behaviours have **no committed test**; they are listed for T below.

| Finding | What changed |
|---|---|
| B1. A run that can never get a place holds back plain jobs and costs warm runners | A run waits, or costs a warm runner, only where a place can still come free. Otherwise the pass is done with it in that pool |
| M1. A full Mac makes the warm Docker runner come and go | The built-in host is asked first. A warm runner goes only once the host has admitted the run's runner |
| Documentation | Both passages of `docs/per-run-runners.md` (lines 66 and 82 before this round) are corrected |

## What was done

- `crates/gridops-core/src/autoscaling.rs`: `PoolPlaces::to_come`, the places that can serve a run now or later. It is
  `pool_room!` for a run without its busy runners, so the two can't disagree. `full_for_a_run` asks for it.
- `crates/gridops-reconciler/src/per_run.rs`: `has_place` drops a run where `to_come` is 0. `make_place` leaves a start on
  the built-in host to be admitted first, and `make_way` then gives up the warm runner.
- `crates/gridops-reconciler/src/main.rs`: `provision_on_host` calls `make_way` between admission and the runner's row.
  `run_start` has the new answer `PossibleOnHost`. New: `host_may_admit`, and `vm_slots`, which the slot watcher uses too.
- `crates/gridops-reconciler/src/tart_lane.rs`: `SlotView::any_free`.
- `docs/per-run-runners.md`, and `evidence.md` (line numbers renewed, six new facts).

## Design decisions

**M1: ask for admission, not only for the free slots.** A look at the free slots says nothing about the Mac's line or
GridOps's own budget there. The warm runner could go while another pool is ahead, and a pool that stops asking leaves the
line. **So the pool now keeps its place in the line** (T's question): it asks on every pass while it has a warm runner to
give up. If no warm runner can go, it does not ask, as before.

**It holds for Docker too.** The same fault exists the other way round: a full Docker host and a warm macOS runner. One
rule for the whole built-in host was simpler than one for the Mac.

**If the host is full, a warm runner of the same kind can still make way,** since it may be what fills the host. This
keeps today's behaviour for a pool whose own warm VM holds the slot.

**A run that waits in a full pool while the Mac is full holds no place.** Without this, a stuck place and a full Mac held
back plain Linux jobs for as long as the Mac was full, which the document says can't happen. Here the free slots are
enough to know, and asking for admission would show the pool as waiting for the Mac when it waits for a place.

**A warm runner on a machine:** its place is not free at once. The admission is given back, and the place is kept for the
run.

## Reuse / extend-vs-new

Extended: `pool_room!`, `PoolPlaces`, `has_place`, `make_place`, `run_start`, `provision_on_host`, `SlotView`. `make_way`
is new because the eviction now has a second moment; it uses `make_room`. `keep_place` and `settled_spares` are parts
of existing functions, split off.

## Architecture notes for A

- `PoolPlaces` (public in `gridops-core`) has one more field.
- In a full pool the order is now admission, eviction, runner row. It was eviction, admission, row. The manager holds
  the admission while the warm runner is removed; it is released if the start doesn't go on.
- No migration (`0068` has the sha256 the brief gives), and no change in the host agent, its protocol, the manager or the
  API. Pools without per-run runners: a place count reads one more number, and no new rule applies.

## Deviations from spec / wireframe

None. The Docker half of M1 goes beyond the brief's wording.

## Tier 1 self-check (incl. tests now GREEN)

```
cargo test -p gridops-core -p gridops-reconciler -p gridops-api --locked --no-fail-fast
    exit 0: 1387 passed, 0 failed (reconciler: 277 passed, T's four among them)
cargo fmt --all -- --check        clean
cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl   clean
local-run.py order cancelled restart missed off   exit 0: 22 runners, 0 problems
```

**Not run:** the `lost` scenario, the other crates' tests, the web job, `redocly lint`.

## Evidence appendix

`docs/handoffs/0409-oldest-run-first/evidence.md`

## Tests that look wrong (for T)

None. Behaviour of this round with **no committed test**. Each passed a throwaway test in a scratch copy, since removed:

1. One place stuck, the other busy, a macOS run waits and every VM slot is taken: a younger plain Linux job starts. With
   a slot free it does not.
2. The pool's own warm macOS runner holds the slot: it goes, and the run starts in the same pass. The stand-in manager
   refuses whatever has been removed, so this needs a small change there.
3. The Docker host is full and the warm runner is a macOS one: it stays over five passes, which write no new event.
4. The warm runner is on a machine and the run's runner is for the built-in host: the admission is given back, no plain
   runner takes the place, and the run starts once the machine has proved the runner gone.
5. A plain job older than the run goes first when a place is made. If its own start is refused, the run gets the place.

The four cases of the last round are still open as well; the brief requires the paused-machine room rule.

## Known issues

- **A full machine still counts as able to start a runner** when the platform runs on machines and on the built-in host
  (`targets::machine_ready` doesn't look at room). A warm runner can then go for a run that only gets a waiting request.
  This is older than this round, found by reading, and now stated in the document. A platform on machines only is fine.
- If the pool's own warm VM gives up its slot while another pool is ahead in the Mac's line, that pool gets the slot.
- A Mac with a free slot but no room in GridOps's own budget still counts as free for a run that only waits for a place.
- From the last round, still true: while a run's request waits for a full machine, plain starts that would replace a stuck
  plain runner on the built-in host also wait.
- From earlier rounds, still true: the built-in Mac has no ten-minute limit; a plain start that is refused stops the
  pool's other plain starts for that pass; the Queued jobs hint is wrong for a job only a manual pool matches; mixed system
  labels under one run label can strand a job; `PUT` refuses the empty `repositoryIds` that `GET` returns; the web app has
  no switch for the setting.

**For the PR body:** copy the text from `docs/per-run-runners.md` again, since it changed.

## Files changed

In this round:

- `crates/gridops-core/src/autoscaling.rs`
- `crates/gridops-reconciler/src/main.rs`
- `crates/gridops-reconciler/src/per_run.rs`
- `crates/gridops-reconciler/src/tart_lane.rs`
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
- `crates/gridops-core/src/per_run.rs`
- `crates/gridops-reconciler/src/builtin_host.rs`
- `crates/gridops-reconciler/src/fleet.rs`
- `docs/disaster-recovery.md`
- `docs/fleet-api.md`
- `docs/fleet-automation.md`
- `docs/handoffs/0409-oldest-run-first/local-run.py`
- `docs/openapi/gridops-v1.json`
- `migrations/0068_per_run_runners.sql`
