# Handoff-F: Phase 6 - Start the oldest waiting run first, with runners registered for one run

**Date:** 2026-12-23
**Branch:** issue-409-oldest-run-first
**Issue:** #409

**Fresh run, round 2, after R's REWORK.** R's blocking finding is fixed. It has **no committed test yet**: the cases for
T are under "Tests that look wrong". The two warnings need no code here; one of them looks wrong to me (see "Known
issues").

| Finding of R | State |
|---|---|
| 1 (block). A younger run passes over an older plain job that goes to a machine | Fixed for all three placements, also for the `host_first` fallback that R had only read |
| 2 (warn). Mac machine and built-in Mac both full: the warm Docker runner is replaced about every 10 minutes | Not changed. Follow-up issue, named in the PR body, as R asks |
| 3 (warn). A waiting run request can hold back plain jobs for up to 10 minutes | Not changed. By reading, it lasts until the next pass at most |

## What was done

- `crates/gridops-reconciler/src/per_run.rs`: new `make_way_on_machines`, which gives up the warm runner for a start that
  goes to a machine. `make_way` takes the runners it may choose from, and gives up none while a place is coming back.
- `crates/gridops-reconciler/src/main.rs`: every machine route of `provision` asks `make_way_on_machines` first.
- `docs/per-run-runners.md`: a paragraph on the older plain job.
- `evidence.md`: line numbers renewed, one fact added.

## Design decisions

**The warm runner goes only if a machine can take the plain start.** R's first suggestion was to give it up before any
machine start. That would bring M1's fault back for machines: with the machine full or offline, the warm runner goes for
a request that only waits, and the run behind it gets nothing. So the rule for runs applies here too:

| The plain job's machines | What happens |
|---|---|
| One has room | A warm runner goes, and the plain job gets the place |
| All full | Only a warm runner on one of them can go. If there is none, the next row applies |
| None can take it | The built-in host is asked, if it can run the job. If it can't, the run behind goes on and the plain job keeps its turn |

**The last row lets a younger run start before an older plain job.** That job could not have started now. The document
already has this rule for runs ("keeps its turn but holds no place").

**No second warm runner for one start.** A start can now ask on the built-in host and then on a machine. `make_way`
therefore stops while a place is on its way back.

## Reuse / extend-vs-new

Extended: `provision`, `make_way`. `make_way_on_machines` is a thin step in front of `make_way`; it reuses `make_room`, `Room`
and `targets::platform_machines`, which `run_start` already uses for the same question.

## Architecture notes for A

None. No public interface, schema, dependency, host agent or protocol change; `0068` has the sha256 the brief gives.
Nothing changes unless a full pool has a warm runner and a run waits.

## Deviations from spec / wireframe

None.

## Tier 1 self-check (incl. tests now GREEN)

```
cargo test -p gridops-core -p gridops-reconciler -p gridops-api --locked --no-fail-fast
    exit 0: 1396 passed, 0 failed, 8 ignored (reconciler: 286 passed)
cargo fmt --all -- --check        clean
cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl   clean
```

A throwaway test, since removed, ran R's setup through three whole passes. The pool has two places, one busy and one held
by a warm macOS runner. A plain Linux job is 8 minutes old, a macOS run 1 minute.

| Case | Committed code (`359523a`) | This change |
|---|---|---|
| `machines_first`, machine has room | the run | the plain job, on the machine |
| The same, built-in host without Docker | the run | the plain job, on the machine |
| `host_first`, Docker host refuses | the run | the plain job, on the machine |
| `machines_first`, machine full, built-in host can run it | the run | the plain job, on the built-in host |
| Machine full, built-in host without Docker | the run | the run |
| Machine offline, built-in host without Docker | the run | the run |

**Not run:** `local-run.py`, the other crates' tests, the web job, `redocly lint`.

**For the next stage:** a scratch copy of the tree shares the run's target folder, and cargo then reuses the copy's test
binary for this tree. One run here silently tested the old code that way. The results above are from after
`cargo clean -p` of the three crates. Do the same after any probe.

## Evidence appendix

`docs/handoffs/0409-oldest-run-first/evidence.md`

## Tests that look wrong (for T)

None. **Needed: tests for finding 1.** R's "Advisory notes" describe the setup.

1. The first case of the table above (required by R).
2. `host_first` with the Docker host refusing.
3. The machine full, with and without a built-in host that can run the job.
4. The machine offline: the run starts.

Not tried even in a throwaway test: a warm runner on the full machine itself, and the guard against a second warm runner.

## Known issues

- **Finding 3, by reading only:** `clean_up` runs at the start of every pass (`crates/gridops-reconciler/src/main.rs:1039`)
  and withdraws waiting run requests once the pool has no room for runs (`crates/gridops-reconciler/src/per_run.rs:209`).
  That room is `to_come` less the busy runners, so it is 0 or less whenever `to_come` is. T should check this before the PR
  body mentions the 10 minutes.
- Finding 2 is open, as above (`targets::machine_ready` doesn't look at room).
- If the run behind is itself for a machine, the warm runner goes before the older plain job is looked at, even when that
  job's own machine is full or offline. Older than this round, not changed.
- **The branch conflicts with `master`** (R's advisory). A merge is a commit, so it is not done here. It is needed before
  the PR can merge.
- From earlier rounds, still true: if the pool's own warm VM gives up its slot while another pool is ahead in the Mac's
  line, that pool gets the slot; a Mac with a free slot but no room in GridOps's own budget counts as free for a run that
  waits for a place; while a run's request waits for a full machine, plain starts that would replace a stuck plain runner
  on the built-in host also wait; the built-in Mac has no ten-minute limit; a plain start that is refused stops the
  pool's other plain starts for that pass; the Queued jobs hint is wrong for a job only a manual pool matches; mixed
  system labels under one run label can strand a job; `PUT` refuses the empty `repositoryIds` that `GET` returns; the web
  app has no switch for the setting.

**For the PR body:** copy the text from `docs/per-run-runners.md` again, since it changed.

## Files changed

In this round:

- `crates/gridops-reconciler/src/main.rs`
- `crates/gridops-reconciler/src/per_run.rs`
- `docs/per-run-runners.md`

In the first round of the fresh run:

- `crates/gridops-core/src/autoscaling.rs`
- `crates/gridops-reconciler/src/tart_lane.rs`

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
