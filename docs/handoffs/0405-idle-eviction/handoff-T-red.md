# Handoff-T-red: Phase 4 - Never evict a runner that is still connecting or has accepted a job

**Date:** 2026-12-23
**Branch:** issue-405-idle-eviction
**Brief / wireframe reviewed:** `docs/handoffs/0405-idle-eviction/brief.md`, issue #405 with its comments; no wireframe (uiSurface false)

## A precondition

N/A. The run is `single-review`, which skips the plan review (A), so there is no `handoff-A.md`. What the brief
leaves to the plan is F's to settle, except the points under "Contract".

## Contract the tests fix

If one of these is wrong for the design, say so in `handoff-F.md` and T changes the test.

1. **"Listening since" is a `tokio::time::Instant`**, not `now_millis()`. The tests let time pass by moving the
   database's times back and advancing tokio's clock. It also cannot jump when the machine's clock is set.
   Compare `registered_at` with `now_millis()` as today.
2. **The lookup** is `GET /orgs/{org}/actions/runners/{id}`, or `GET /repos/{owner}/{repo}/actions/runners/{id}` for a
   runner with a `target_repository_id`.
3. **`idle_fleet_runner_to_evict(database, pool_id, now)` keeps its signature** for the two existing tests that call it
   (one is #409's). If production no longer needs it, a `#[cfg(test)]` wrapper that answers the first candidate will do.
4. **No answer from GitHub keeps a runner at any age.** The brief says "any error: keep" and also "not shown `online`
   within the limit: may be taken". The tests read the second as GitHub *saying* the runner is offline. Otherwise a
   GitHub outage after a restart would make every runner older than ten minutes a candidate.

## Tests authored

11 new tests. 10 are in `crates/gridops-reconciler/src/idle_eviction_tests.rs` (integration): whole passes on a real
database file, the existing fleet machine and the stand-in GitHub. The machine has room for exactly the runners it
runs, and the pool may have 15, so fleet work always waits. This is the cheapest tier that shows the pick, GitHub's
answer and the removal together.

| Test | Pins |
|---|---|
| `a_slow_connection_is_not_idle_time_and_an_idle_runner_makes_room` | **Runner A.** Wanted 1 and 5: kept while GitHub shows it offline and for the whole grace after a pass first sees it online; then removed, and the waiting runner gets its place. For an organization's and a repository's runner |
| `a_lost_connection_starts_the_grace_period_again` | Offline drops what was noted |
| `a_runner_that_never_connects_is_taken_only_past_the_registration_limit` | Wanted 3: kept at 9 minutes, taken at 11. With nothing waiting it is kept and GitHub is not asked |
| `a_runner_github_cannot_be_asked_about_is_kept` | A 500 (also past the limit), no GitHub id, no credentials |
| `a_connecting_runner_does_not_hide_an_idle_one_behind_it` | More than the first candidate is looked at |
| `a_job_queued_anywhere_in_its_organization_keeps_a_runner_that_could_take_it` | **Runner B.** Wanted 2 and 4. Then evicted although other jobs are queued: for macOS, for another run's label, of a finished run, of another organization |
| `a_runner_that_accepted_a_job_is_kept_before_its_row_says_so` | **Runner F.** Wanted 2, both cases: only GitHub's `busy` shows it, or only the job's `runner_name` does. No removal is tried |
| `two_passes_at_once_take_one_idle_runner_once` | Both passes hold GitHub's answer before either acts: one removal, one audit row, the other two runners kept, the grace unspoilt |
| `rebalancing_takes_no_runner_that_connects_or_has_a_job` | Sibling `evict_surplus_runner`: the settled-idle rule with its grace; an idle runner is still moved |
| `a_smaller_pool_loses_an_idle_runner_at_once_and_none_with_a_job` | Sibling, the excess removal: a runner an open job names stays; an idle one goes at once, however new, so no grace there |

One is in `crates/gridops-core/tests/per_run_runners.rs`, beside #409's:

| Test | Pins |
|---|---|
| `an_open_job_of_any_run_that_names_a_plain_runner_keeps_it` | The widened `runner_is_settled_idle!` through `SETTLED_RUNNERS`: by name, GitHub id and `current_job_id`; a finished job does not count |

`maybe_scale_down` gets no test: it only lowers the desired count.

**Harness changes.** The stand-in GitHub answers for one runner and can hold two such answers together; it also
records removals from a repository. `later` and `sql` in `per_run_runner_tests.rs` are now `pub(crate)`; #409's tests are
otherwise untouched. The reconciler's dev-dependencies get tokio's `test-util`, as two other crates have.

## RED confirmation

`cargo test -p gridops-reconciler -p gridops-core --locked --no-fail-fast`, under the run's build environment and
process guard: exactly these 11 tests fail (reconciler 220 passed, 10 failed; `per_run_runners` 4 passed, 1 failed).
`cargo fmt --all -- --check` and CI's clippy command on the two crates are clean.

Numbers are the runners still in service after the pass, longest running first. `left` is what today's code did.

```
a_slow_connection_...            3 minutes in; repository: None                          left: []      right: [0]
a_lost_connection_...            first seen listening                                    left: []      right: [0]
a_runner_that_never_connects_... before the limit                                        left: []      right: [0]
a_runner_github_cannot_be_...    GitHub fails                                            left: []      right: [0]
a_connecting_runner_does_not_... neither is known idle                                   left: [1]     right: [0, 1]
a_job_queued_anywhere_...        the job waits                                           left: []      right: [0]
a_runner_that_accepted_a_job_... GridOps has heard of the job: false; 0 minutes on       left: []      right: [0]
two_passes_at_once_...           first seen                                              left: [1, 2]  right: [0, 1, 2]
rebalancing_takes_no_runner_...  removed while it connects
a_smaller_pool_loses_...         left: [the idle runner]  right: [the runner with the job]
an_open_job_of_any_run_...       idle though an open job names it by: ["name", "GitHub id", "current job"]
```

A, B and F fail for the issue's reasons: evicted while connecting, evicted although a job it could take is queued in
its organization, evicted with a job. B also confirms the issue's guess about organization runners.

**The tests can be met.** A throwaway prototype outside the worktree, since removed, passed the whole reconciler suite
(230) and `per_run_runners`. It was crude and is not a design. 16 faults were then put in one at a time, and each made
the test meant for it fail: no `busy` check, no drop when offline, only the first candidate, no limit, taken as soon as
offline, no grace, no claim before the removal, a repository's runner looked up at the wrong path, every organization's
jobs or none counted, the macro not widened, an error read as offline, and two each for the two siblings.

## Found while writing the tests

1. **Two passes remove the same runner twice** unless one claims it first. In the prototype, taking its entry out of the map
   was the claim. That covers one process, which is what the test runs. Two reconciler *processes* (an overlap during a
   deploy) have a map each, and there the prototype did remove it twice. Not pinned: guard it in the database or say so.
2. **The obvious widening of the macro changes #409's plans.** With `target_run_id IS NULL OR taken.run_id=...`, SQLite
   reads every open job (`workflow_jobs_open_created_idx`) for per-run runners too, instead of the run's own through
   `workflow_jobs_run_status_idx`. Keep the two cases apart so that per-run runners keep their index. For a plain runner the
   partial index is what there is: `runner_name` has none.
3. **"Could take" goes by operating system only, as today.** A queued job for `ubuntu-latest`, or for a label no pool has,
   keeps a Linux runner. Per repository that was rare. Over a whole organization it may keep every idle runner for as long
   as any such job waits. The brief asks for today's rule, so no test decides this. Weigh it, and name it on the PR.
4. **A runner seen online that is offline past the limit:** the brief drops its entry when it goes offline, so afterwards it
   looks like one that never connected and is taken at once. On a high-loss host that may be a runner with a job.
   The tests leave it open. Keeping "was seen online" would settle it.
5. **`delete_runner` goes on when GitHub answers the removal with an error**, so it is a last line only for the refusal
   "running a job". Not to be fixed here; it is why no test relies on it.
6. **Other rules that remove a runner that is not busy:** the rotation of outdated runners and the wind-down when the
   built-in host is switched off. The brief does not list them. For the PR as found and not fixed.

## Notes for F

- A new field on `Reconciler` needs its line in the literals of six test files and of `main.rs`'s own tests. Adding it
  there is fine. `Setup::second_reconciler` stands for another process, so give it a map of its own.
- Keep each new query on `runners` or `workflow_jobs` a named constant. T writes the plan tests at Phase 6, since the
  SQL does not exist yet, and today's would pass them.
- State the bound on candidates. The tests need at least two.

## Not covered by these tests

- Query plans (Phase 6).
- A job GitHub handed out that neither GridOps nor GitHub's runner API shows yet. No signal shows it.
- What the real GitHub says about a runner that is acquiring a job. The stand-in follows the brief.
- A reconciler restart. It empties the map and so restarts the grace, which is the first-seen case again.

## Ready for F

RED is valid. F may implement against these tests.
