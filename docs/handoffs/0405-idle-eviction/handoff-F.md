# Handoff-F: Phase 6 - Never evict a runner that is still connecting or has accepted a job

**Date:** 2026-12-23
**Branch:** issue-405-idle-eviction
**Issue:** #405

## What was done

- `crates/gridops-core/src/per_run.rs`: new `open_job_names_runner!`, used by `runner_is_settled_idle!`, so that check now
  also holds for a plain runner (any run's open job). New `RUNNERS_WITH_AN_OPEN_JOB`.
- `crates/gridops-core/src/github.rs`: `GitHubClient::runner`, the lookup of one runner by its GitHub id.
- `crates/gridops-reconciler/src/sightings.rs` (new): in memory, how GitHub showed each runner and since when.
- `crates/gridops-reconciler/src/main.rs`: the eviction asks the database, then GitHub, then claims the runner. The two
  siblings are fixed. `registration_target` is taken out of `delete_runner`, for both to use.
- `crates/gridops-reconciler/src/per_run.rs`: `settled`, taken out of `make_room` so that rebalancing can use it.
- `crates/gridops-reconciler/src/fleet.rs`: `REGISTRATION_TIMEOUT_MILLIS` is visible to the eviction. Still one constant.

No migration, no agent or protocol change.

## The four facts the brief asks to confirm

1. **Organization runners: confirmed.** A pool that is not of scope `repository` records no `target_repository_id`, so the old
   condition always held. T's test B failed on the old code for this reason.
2. **`online` is the process start: confirmed.** `follow` sets it with `registered_at` when the placement runs.
3. **`busy` arrives late: confirmed.** Only `associate_runner_with_job` or a refused removal sets it for a GitHub runner here.
4. **The registration limit** covers only a placement in `registering`, that is, before its start is issued. I found nothing
   but this eviction that ends a runner that is running and never connects, unless its process exits.

## How each Wanted item is met

| Wanted | By |
|---|---|
| Connecting is not idle time | The grace counts from the first pass that saw the runner online and not busy, unbroken since |
| A runner with a job stays | No open job of any run names it; no job it could take waits; GitHub does not say `busy`; GitHub may still refuse the removal |
| Never connects: removed | Offline, never seen online, and running for `REGISTRATION_TIMEOUT_MILLIS`. Only while fleet work waits |
| Organization runners | Jobs in every repository of the pool's installation, with today's OS rule |
| Really idle: released | As before, but later: see Known issues 1 |

## Design decisions

- **The claim is in the database.** `CLAIM_IDLE_FLEET_RUNNER` renews `updated_at` only if every database condition still
  holds. A job that arrived while GitHub was asked keeps the runner, and of two passes *or processes* one removes it. That
  is meant to close T's finding 1, but only the case of two passes in one process has a test.
- **A runner that was online and is now offline** (T's finding 4) is not taken at once past the limit. It must have been
  offline for the same limit since a pass noticed. The brief would drop its entry, which makes it look never connected.
- **Bounds.** At most 8 lookups per pool and pass, 10 seconds together. After a timeout the pass evicts nothing in that pool.
  Runners without a GitHub id use up none of the 8. An error keeps that runner and the next one is asked.
- **"Not found" is an error, so the runner stays**, as the brief says for any error.
- **The map forgets** a runner on its removal, or after 2 hours without a lookup. The pass interval can be an hour, so a
  shorter time could stop evictions altogether.
- **The status must also be unchanged for the grace** (`updated_at`), as today. Otherwise a runner that serves several jobs
  could go right after one.
- **Open jobs lead the job lookup** (`INDEXED BY`, `CROSS JOIN`). Going by repository would read all of an organization's runs.
- **`idle_fleet_runner_to_evict` is now `#[cfg(test)]`**, as T's contract 3 allows.

## Siblings

| Path | Fault? | Done |
|---|---|---|
| `evict_surplus_runner` | Yes, no grace and no job check | Only runners that pass `per_run::settled` |
| Excess removal in `reconcile_pool` | Yes, for a runner with a job | One an open job names stays. No grace, since a smaller pool must shrink at once, so it can still remove a connecting runner |
| `maybe_scale_down` | Removes no runner | Nothing |
| `make_room` (#409) | Its check missed plain runners' jobs | Fixed by the wider macro |
| Rotation of outdated runners; wind-down of the built-in host | Yes, both go by `busy` only | Not fixed, not in the brief. For the PR |

## Reuse / extend-vs-new

Extended: `runner_is_settled_idle!`, `SETTLED_RUNNERS`, the eviction's own query, `RunnerTarget`, `JitRunner`.
New: `sightings.rs`, the in-memory map the brief asks for, in a file of its own as `tart_lane.rs` is.

## Architecture notes for A

- New module `sightings`; new field `Reconciler::sightings`, shared by clones.
- New public items in `gridops-core`: `GitHubClient::runner`, `open_job_names_runner!`, `RUNNERS_WITH_AN_OPEN_JOB`.
- A pass now makes GitHub requests for a pool with waiting fleet work: at most 8 each, so at the default 30-second interval
  at most 960 an hour per pool.

## Deviations from spec / wireframe

- The offline rule above, which keeps more runners than the brief's.
- The brief says entries leave with their runner. Those removed by another path leave after 2 hours instead.

## Tier 1 self-check (incl. tests now GREEN)

`cargo test -p gridops-reconciler -p gridops-core --locked --no-fail-fast`: exit 0. Reconciler 230 passed, 0 failed, with
T's 10; `per_run_runners` 5 passed, with T's 1; all other core suites passed.

After that run one constant was respelled for clippy (`Duration::from_hours(2)`, same value). Then:

```
cargo test -p gridops-reconciler --locked idle_    21 passed; 0 failed
cargo fmt --all -- --check                         clean
cargo clippy -p gridops-core -p gridops-reconciler --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl
                                                   clean
```

Not run: the rest of the workspace, a server start, anything against the real GitHub.

**Query plans**, read once by hand from the compiled SQL on an empty, migrated file (SQLite 3.46.1 of the system's Python, not
the bundled one):

| Query | `runners` | `workflow_jobs` |
|---|---|---|
| `IDLE_FLEET_RUNNERS` | `runners_pool_status_idx` | `workflow_jobs_run_status_idx`, `workflow_jobs_open_created_idx` |
| `CLAIM_IDLE_FLEET_RUNNER` | by id | the same two |
| `SETTLED_RUNNERS`, `RUNNERS_WITH_AN_OPEN_JOB` | by id | the same two |
| `SETTLED_RUN_RUNNERS` (#409) | `runners_pool_status_idx` | the same two |

## For T: the plan tests

- The open-job index shows as `SCAN ... USING INDEX workflow_jobs_open_created_idx`. That reads the open jobs only and is
  intended. A full scan is a `SCAN` of the table without `USING INDEX`.
- `SETTLED_RUN_RUNNERS` now lists that scan too. It is behind `target_run_id IS NULL`, so it should not run for a per-run
  runner; the plan cannot show that, and I did not measure it.
- Not tested: two processes at once, the offline rule for a runner once seen online, the bound of 8, the 10 seconds.

## Evidence appendix

`docs/handoffs/0405-idle-eviction/evidence.md`

## Tests that look wrong (for T)

None. Seven literals in six test files got the line `sightings: Arc::default()`, as T's handoff allows; `second_reconciler`
has a map of its own.

## Known issues

1. **An idle runner is released later than before.** GitHub is asked only once fleet work waits, so the grace starts then:
   about 2 minutes more, also for a runner idle for hours, and again after a reconciler restart.
2. **Left over:** a job GitHub handed out that neither GridOps nor GitHub's runner API shows yet. If GitHub does not refuse the
   removal, the runner goes and the job is delayed or lost. The issue's runner B had its job queued again by GitHub.
3. **After a restart** a runner that was online before and is offline now counts as never connected, so past the limit it is
   taken at the first lookup.
4. **"Could take" goes by OS only** (T's finding 3), as the brief asks. Over an organization, a waiting job that names no OS, or
   a label no pool has, keeps every idle fleet runner whose OS does not rule it out.
5. **GitLab fleet runners are no longer evicted:** they have no GitHub id. They leave by their own wait timeout, 10 minutes
   unless the pool sets another.
6. **Between lookups nothing is seen.** A connection lost and restored between two of them does not restart the grace.
7. **More than 8 runners that must stay** at the head of the order hide an idle one behind them until some change.
8. **Follow-up, not added:** a runner that never connects is not removed while no fleet work waits.
9. `delete_runner` goes on when GitHub answers a removal with an error other than "running a job" (T's finding 5). Not changed.

## Files changed

- `crates/gridops-core/src/github.rs`
- `crates/gridops-core/src/per_run.rs`
- `crates/gridops-reconciler/src/fleet.rs`
- `crates/gridops-reconciler/src/main.rs`
- `crates/gridops-reconciler/src/per_run.rs`
- `crates/gridops-reconciler/src/sightings.rs` (new)
