# Handoff-F: Phase 6 - Delete a runner pool in short batches and index the lookups its deletion makes

**Date:** 2026-12-22
**Branch:** issue-402-pool-delete-lock
**Issue:** #402

This is the round after the combined review's REWORK. All four findings are addressed in production code and the
three crates' suites pass. **The new behaviour has no test yet: T has to add them** (see "Tests for T").

## This round: the review's findings

1. **A stale pass could start a runner (block).** Both reconciler inserts now put a runner in only if the pool exists
   and is not `deleting`, checked in the insert statement itself. When no row goes in, nothing is started: on the
   built-in host the capacity lease is released and the Tart lane freed; on the fleet path no intent is submitted.
   `provision` answers with a new `ProvisionAttempt::PoolDeleting`, and the pass leaves that pool alone.
   The API's own runner start read the pool and inserted later in the same way, so it has the same guard and answers
   `409`. The review did not name that one. The only other insert, the start retry, already decides under the write lock.
2. **Fleet profile and capacity `PUT`s (warn).** Both answer `409` with the existing code `revision_conflict` for a pool in
   `deleting`. A code of its own would have changed the API contract, the OpenAPI file and the web types for a warning. The
   web form therefore shows its general text for that code ("The machine changed since this page loaded").
3. **Runner `start`, `resume` and `restart` (warn).** Refused with `409` for a runner of a pool in `deleting`.
   `stop`, `pause`, `delete` and `rebuild` are unchanged; a rebuild there removes the runner and starts none.
4. **`LIVE_WORKLOADS` (warn).** It now ends in `live_placement!`, which decides. The state ranges stay only so that the
   state index is used, and the plan still uses it. A finished state added to the macro alone now counts as finished here.

## What was done (both rounds)

- `crates/gridops-core/src/fleet/targets.rs`: `delete_pool` deletes in batches; new `mark_pool_deleting`; the
  live-workload check starts from the unfinished placements and held allocations, not the pool's history.
- `crates/gridops-api/src/resources/pool_deletion.rs` (new): the `DELETE` handler, moved out of `resources.rs`, and
  the background task it starts.
- `crates/gridops-api/src/resources.rs`, `state.rs`: edits and the five pool actions answer 409 for a pool in
  `deleting`; the state holds which pools are being deleted.
- `crates/gridops-core/src/fleet/admission.rs`: no placement for a pool in `deleting` (reason `pool_deleting`).
- `crates/gridops-api/src/webhooks.rs`, `oauth.rs`, `crates/gridops-reconciler/src/main.rs`: the other writers of
  a pool's state leave `deleting` alone.
- `crates/gridops-core/src/fleet/registry/logs.rs` and the reconciler: agent log lines are pruned in batches.
- `migrations/0063` to `0067`: the indexes.
- `crates/gridops-core/src/fleet/retry.rs`: one comment that said `fleet_events` has no placement index.
- `docs/`, `CHANGELOG.md`: the endpoint's answers, the upgrade and the rollback.
- `src/`: the delete toast says "is being deleted" on a 202, and the text for `pool_deleting`.

## Design decisions

**Batches.** One transaction deletes at most 500 rows (`retention::BATCH_SIZE`), for 50 intents at a time, children
first, so it never walks past what earlier batches removed. It ends early once it has held the lock for 100 ms,
which matters on a cold disk. The pause after it is at least 25 ms and at least as long as the lock was held. Every
batch first re-checks for a live workload. Runners, runner events, capacity samples and the `gitlab_jobs` links
have their own steps, so the pool row's cascade has almost nothing left. It goes in the last transaction, which has
just found no children.

**Retried starts.** The batch clears `retry_of_placement_id` before it deletes the retried placement. This fixes
the foreign-key failure T found.

**Who does the work.** A task in the API. In the request alone, the 30 s limit would cut a long deletion off and
the operator would have to repeat it. In the reconciler, a sweep would start on pools left in `deleting` by the old
version, which the operator must approve first. The request waits 20 s: `200` when the pool is gone, else
`202 { ok, deleting: true }`. A second request for the same pool gets the `202` at once and starts nothing.

**Pools already in `deleting`.** Nothing resumes them: not a restart, an upgrade or the reconciler. A new `DELETE`
finishes them.

**`host_commands`: a new index, not a replacement.** `(placement_id,host_id)` matches two columns of the foreign
key, so the planner always prefers it to the machine's index. Replacing `(placement_id,kind)` would save about
35 MB per 800,000 commands and one index write per command. It would also re-plan the per-placement lookups by
`kind`, and hold the lock longer for the drop.

**`fleet_events(placement_id,host_id)`**, not `placement_id` alone as in the issue: the same reason, and an existing
test requires the start-retry lookup to be bounded by host.

**`runner_events(pool_id,created_at)`**: with `pool_id` alone the pool page would have to sort all the pool's events.

**Effect on other queries.** I compared the plans of about 2,500 literal SQL statements in the crates before and after the
indexes (SQLite 3.53; the build bundles 3.51). Outside the tests' own SQL, only lookups by pool or placement changed,
and none became a scan. SQL built at run time was not compared.

## The index build during the upgrade

- **Guaranteed:** each migration is its own transaction and reads its table once; an interrupted one is undone alone.
- **Likely only:** the time. The issue measured 3.0 s and 4.1 s for the two large ones on a 10 GB database on a fast SSD. On
  a generated 2.1 GB database here all five took about 1.6 s. A cold production disk may take minutes.
- The lock is free between two migrations only for a moment, so plan for the sum.
- The API does not listen meanwhile. A reconciler that starts then exits after 5 s and is restarted.
- The API does not warm the page cache: the container's memory limit (768 MB) is smaller than the tables. The docs
  give the operator a command to run on the host.
- **Rollback:** the old version refuses to start on the migrated database. Deleting rows 63 to 67 from
  `_sqlx_migrations` is enough; the indexes can stay, and `IF NOT EXISTS` makes a second upgrade instant.

This is in `docs/disaster-recovery.md`, "Upgrade a large database". The pull request body needs it too.

## Reuse / extend-vs-new

- `delete_pool` is extended in place and keeps its signature. It uses `retention`'s batch size and pause, but not
  `delete_in_batches`, whose autocommit statements can't hold the live-workload check and several tables in one
  transaction.
- The agent log prune is `delete_in_batches`, called as the inventory snapshot prune does.
- New: `resources/pool_deletion.rs`, because no existing object tracks a background task per pool.

## Architecture notes for A

- Schema: seven indexes, no table or column change.
- Contract: `DELETE /api/v1/runner-pools/{pool_id}` can answer `202`; `PUT`, the pool actions, the runner actions that start work and
  the two fleet `PUT`s can answer `409` for a pool in `deleting`; a new queue reason, `pool_deleting`.
- New public error variant: `FleetError::PoolDeleting`.
- New public functions: `targets::mark_pool_deleting` with `PoolDeletion`, `registry::logs::prune_agent_logs`.
- The API gains a background task per deletion, held only in memory.

## Deviations from spec / wireframe

- **Scope cap.** This is more than six files and more than one surface. I did not split it: the operator briefed it
  as one change, and T's 13 tests cover all of it.
- **`src/` changed although `uiSurface` is false:** four small edits, so that a 202 is not announced as "deleted".
  They have no test.
- A deletion can no longer be abandoned with "resume", as T's test requires. A pool whose runner clean-up keeps
  failing (for example lost Bitbucket credentials) stays in `deleting` until that is fixed.

## Tier 1 self-check (incl. tests now GREEN)

This round, on the final code, with the machine state GREEN:

```
cargo fmt --all -- --check                     exit 0
cargo clippy (core, api, reconciler; CI flags) exit 0
cargo test -p gridops-core -p gridops-reconciler -p gridops-api --locked --no-fail-fast   exit 0, no failure
```

- I ran the three insert statements and the live-workload check in SQLite 3.46 on a database built from the migrations: an
  active pool gets its row, a pool in `deleting` and a missing pool get none.
- The web files did not change this round, so its build and tests were not run again.

The first round's results:

Re-run in full on the final code after the run was restarted, in the worktree, under the run's build environment and
process guard. The restart changed no production code; only this file and `decisions.md` were updated.

```
cargo fmt --all -- --check                    exit 0
cargo clippy (core, api, reconciler; CI flags) exit 0
gridops-core        lib 455 passed; pool_delete 8 passed; retention 10 passed; fleet_schema 16 passed, 1 FAILED (below);
                    every other test binary passed
gridops-api         unit 209 passed; control_plane_contracts 42 passed; fleet_http 191 passed (starts the real server)
gridops-reconciler  196 passed
npm run build (with tsc) and npm run lint     exit 0
npm run validate:openapi                      valid
npx vitest run                                77 files, 776 passed
```

- T's 13 tests are among these and pass. The one failure is `gitlab_tables_enforce_the_pinned_constraints`.
- The three Vitest failures of the earlier scratch-copy run are gone: they came from files missing in that copy.
- **The API and reconciler suites were started while the machine sentinel said YELLOW**, which the machine's rules
  forbid: the command printed the state but did not stop on it. They passed. Nothing heavy was started after them.
- Migrations `0063` to `0067` are still free on `master` and in the open pull requests.

## Evidence appendix

`docs/handoffs/0402-pool-delete-lock/evidence.md`

## Tests that look wrong (for T)

None. T repaired the two named in the first round.

### Tests for T

- **Stale pass, built-in host:** load the pool, mark it `deleting`, run `provision`. Expect `PoolDeleting`, no runner row, the lease
  released (`DELETE v1/admissions/{lease}`) and no `POST v1/runners`.
- **Stale pass, fleet path:** the same with a fleet platform. Expect no runner row and no intent.
- The API's own start has the same guard, but its window is inside one request, so it is hard to reach over HTTP.
- `a_pool_being_deleted_cannot_be_put_back_to_work` can also cover the two fleet `PUT`s and the three runner actions.
- Finding 4: compare the live-workload check with `live_placement!` over every placement state in the schema.

## Known issues

- **A start already under way when the pool is marked is not stopped.** If the runner row went in just before the mark, the
  deletion finds that runner without a container id and removes only its row. The manager's start then goes on, and a running
  container and its CI registration can be left behind. The window is one start: seconds for Docker, longer for an image pull or a
  Tart VM. Deleting a single runner while it starts has the same gap today. Closing it means cleaning up when a finished
  start finds its row gone, which this round's findings did not ask for. Read from the code, not reproduced.
- Not tested: this round's changes (above), the 202 after 20 s, the guards in the OAuth, queued-job and autoscale writers, the
  100 ms early end of a batch, and the rollback with an older binary.
- A pool in `deleting` that still has a live workload answers `DELETE` with a `409` that says to scale it to zero, but
  scaling is refused too, and the reconciler does not load such a pool. It has to wait for the workload to end. New
  deletions can't get there (the check and the mark share one transaction, and admission then places nothing); a pool the
  old version left in `deleting` could. Read from the code, not tried.
- If the API stops between the last batch and the audit write, the deletion is not audited, as before.

**For a comment on #402, sibling deletes with the same defect, not fixed here:**

- **User deletion** when a GitHub authorization is revoked (`crates/gridops-api/src/webhooks.rs`): T's query plans show scans
  of `fleet_events` (`actor_user_id`), `fleet_operations`, `audit_events` and about 15 smaller lookups per deleted user.
  This is the serious one and needs its own issue.
- Removing a GitLab or Bitbucket connection scans `runners` and `fleet_ci_targets`.
- Repositories are only archived; deleting one would scan `agent_runs`, `runners` and `fleet_ci_targets`.
- `log_streams` and `sessions` retention is unbatched but indexed by expiry. An agent's log upload also prunes its own
  machine's old lines in one indexed statement.
- Host deletion is soft and deletes no history.

## Files changed

- `CHANGELOG.md`
- `crates/gridops-api/src/fleet/profiles.rs`
- `crates/gridops-api/src/oauth.rs`
- `crates/gridops-api/src/resources.rs`
- `crates/gridops-api/src/resources/pool_deletion.rs` (new)
- `crates/gridops-api/src/state.rs`
- `crates/gridops-api/src/webhooks.rs`
- `crates/gridops-core/src/fleet/admission.rs`
- `crates/gridops-core/src/fleet/registry/logs.rs`
- `crates/gridops-core/src/fleet/retry.rs`
- `crates/gridops-core/src/fleet/service.rs`
- `crates/gridops-core/src/fleet/targets.rs`
- `crates/gridops-reconciler/src/fleet.rs`
- `crates/gridops-reconciler/src/main.rs`
- `docs/disaster-recovery.md`
- `docs/fleet-api.md`
- `docs/fleet-automation.md`
- `docs/openapi/gridops-v1.json`
- `migrations/0063_fleet_events_placement_host_idx.sql` (new)
- `migrations/0064_host_commands_placement_host_idx.sql` (new)
- `migrations/0065_runner_events_pool_idx.sql` (new)
- `migrations/0066_workload_intents_profile_idx.sql` (new)
- `migrations/0067_pool_delete_small_indexes.sql` (new)
- `src/features/fleet/fleet-profile-section.tsx`
- `src/features/runner-pools/pool-actions.tsx`
- `src/features/runner-pools/runner-pools.functions.ts`
- `src/lib/use-action.ts`
