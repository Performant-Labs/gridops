# [fix(fleet): never evict a runner that is still connecting or has accepted a job](https://github.com/Performant-Labs/gridops/issues/405)

- Title (Conventional Commit): fix(fleet): never evict a runner that is still connecting or has accepted a job
- Closes (PR body): #405
- Refs (PR body): #295 (not fixed here; named only where it matters), #409 (this branch is cut from its work and needs its idle check)
- Review-rigor: single-review (the operator's choice; if the pipeline refuses it for a change with a migration, report and stop, do not pick another level). The aim is no migration.
- uiSurface: false
- Branch: issue-405-idle-eviction
- Based on: branch `issue-409-oldest-run-first` at d43d7c1 ("f -- implementation done"), then #402's head merged in (`5a44a3d`, and `e8c6f12` recorded with `-s ours`, same tree). The PR's base is `master`, so until #409 merges its diff also shows #409's commits: the PR body says so at the top, names the commit where #405 starts, and says that #409 merges first. #409 is still under test and review, so later commits of it may be merged into this branch at a stage boundary; the coordinating session sends the hash. Never edit in #409's worktree.

The issue body (#405) is the problem statement and "Wanted" is the acceptance criteria: `gh issue view 405 --repo Performant-Labs/gridops --json title,body,comments`. This brief adds the operator's decisions and the code map. #295 is read only to know what is out of scope.

## What the code does today (read it; the plan confirms each point)

`evict_idle_fleet_runner` / `idle_fleet_runner_to_evict` / `IDLE_FLEET_RUNNER_TO_EVICT` (`crates/gridops-reconciler/src/main.rs`, near `FLEET_IDLE_EVICTION_GRACE_MS`, called once per pass from `reconcile_pool` when provisioning is not blocked) pick **one** runner with `LIMIT 1`, ordered by `updated_at`:
- `status IN ('online','idle')`, `busy=0`, `updated_at < now - 2 min`, no `target_run_id` (#409), it has a workload intent, and some other intent of the pool is `queued`;
- no job is queued or waiting in `r.target_repository_id`'s repositories that this runner's OS could take.

Facts to confirm in the code and to state in the plan:
1. **Organization runners.** `target_repository_id` is NULL for a runner of an organization pool (`provision` records `None`), so `run.repository_id=r.target_repository_id` is never true and the last condition holds for every such runner, whatever is queued in any repository. The issue suspects this: confirm it, with a test that fails today.
2. **What "online" means for a fleet runner.** The fleet's `follow` (`crates/gridops-reconciler/src/fleet.rs`) sets `status='online'` and `registered_at=now` when the *agent* reports the container running. That is the time the process started, not the time it began to listen to GitHub: a runner that needs minutes to connect is `online` and "idle" the whole time. `updated_at` is only renewed when the status changes, so after 2 minutes it looks idle.
3. **`busy` and the job link arrive late.** `busy` and `current_job_id` are set by the `in_progress` webhook (`associate_runner_with_job` in `crates/gridops-core/src/db.rs`). A runner that accepted a job still looks idle until then, and `delete_runner` only keeps it if GitHub refuses the removal (a job being acquired is not always refused: runner B in the issue).
4. **The registration limit.** `REGISTRATION_TIMEOUT_MILLIS` (10 min, `fleet.rs`) gives up a placement that sits in `registering`. State exactly what it covers and what it does not: whether a runner that is *running* but never connects to GitHub is ended by anything today other than this eviction.

## Behaviour (all of the issue's "Wanted" list)

**One rule in one place (#409's check).** #409 wrote `runner_is_settled_idle!` (`crates/gridops-core/src/per_run.rs`, with `SETTLED_RUNNERS` and `SETTLED_RUN_RUNNERS`): `online`/`idle`, `busy=0`, not deleted, `COALESCE(registered_at,updated_at) <= $before`, and no open job of **its run** names the runner by name, GitHub id or `current_job_id`. It cannot serve a plain runner as it is, because it looks for open jobs with `taken.run_id = runner.target_run_id`, which is never true when the run id is NULL. Reuse it, do not copy it: widen the one macro so that for a runner with no run id it looks at every open job (`taken.status<>'completed'`) that names the runner, and keep the macro's meaning for a per-run runner exactly as it is, so #409's tests pass unchanged. Use it in `IDLE_FLEET_RUNNER_TO_EVICT` and in any other removal below. Do not touch #409's tests except to add cases. Index use: the lookups on `workflow_jobs` by runner name, runner id and job id must use an index; the plan test shows it (see "Query plans"). If none exists for a plain runner's lookup, say so and prefer reading through the runner's own rows (`current_job_id`, `last_job_id`) and the run id of recently seen jobs rather than adding an index; a migration is the last resort (see below).

**1. Time spent connecting never counts as idle.** The grace (`FLEET_IDLE_EVICTION_GRACE_MS`, 2 minutes) is counted from the moment the runner is *known to be listening*, not from `registered_at` / `updated_at`.
- What the server can know: GitHub's own record of the runner. `GitHubClient` already has `runner_by_name` (a paged listing: too heavy for every candidate every pass) and `JitRunner { id, name, status, busy }`. Add a lookup of **one** runner by its GitHub id (`GET /repos/{owner}/{repo}/actions/runners/{id}` or `/orgs/{org}/actions/runners/{id}`, the same targets `delete_runner` uses) and use it only for the runner the SQL picked, never for the pool. GitHub says `online` only once the runner has a session. A runner without a `github_runner_id`, an answer other than `online`, `busy: true`, any error, no installation token: **keep the runner** (the server cannot tell).
- When it was first seen listening: the reconciler records, in memory (a small map in `Reconciler`, runner id → time first seen `online` on GitHub, dropped when the runner is gone or seen offline), the first pass that saw it online, and the grace counts from there. A restart of the reconciler restarts the grace: that errs on the side of keeping the runner, and the plan says so. No migration, no agent change, no new report. If the plan finds something better that needs neither a migration nor an agent change, it may use it and says why; a migration only if nothing else can make "listening since" durable, and then it comes after #409's `0068` (check the next free number again before the PR) with plan tests, and the PR says why.
- The map must be safe with several passes at once (a `Mutex`), and bounded (entries leave with their runner).
- Because the pick is now filtered by GitHub's answer, the function must not stop at the first candidate: a connecting runner at the head of the order must not hide a really idle one behind it. Look at several candidates (a small fixed bound, say 8) in order, ask GitHub only for as many as needed, and take the first that is settled. State the bound.

**2. A runner that has accepted a job is never evicted, also while GitHub shows it as not busy.** The server cannot see GitHub's internal assignment, so the rule is what it can know, and *when it cannot tell, keep the runner*:
- the widened `runner_is_settled_idle!` (no open job names it, any run);
- a job that this runner could take and that is queued or waiting in **any** repository it can serve keeps it (this is the same condition as item 4, and is what covers a job that is assigned but still shown `queued`);
- GitHub `busy: true` keeps it; so does a refused removal, as `delete_runner` does today;
- `delete_runner` stays the last line, not the only one.
Say in the plan what is left over (a job handed out that neither GridOps nor GitHub's runner API shows yet) and what happens then. Do not pretend it is closed: write it on the PR.

**3. A runner that never connects is still removed, by the registration limit.** A running runner that GitHub has not shown `online` within the registration limit counted from `registered_at` (reuse `REGISTRATION_TIMEOUT_MILLIS`: make it one constant used in both places, do not add a second number) is not "connecting" any more: the eviction may take it while fleet work waits for capacity, as the registration limit takes a placement that never registers. This is the only case in which a runner that GitHub does not show as listening may be picked. Keep this to the eviction's own condition (other fleet work waits); a rule that removes such runners with no work waiting is a new behaviour: do not add it, list it on the PR as follow-up. Test: a runner that never connects is removed once past the limit and kept before it.

**4. Organization runners look at every repository they can serve.** For a runner with no `target_repository_id`, "no queued job" looks at the jobs of every repository of the runner's installation (`repositories.installation_id = runner.installation_id`, and the pool's account) that the runner could take, with the same label/OS rule as today. A runner with a repository keeps today's rule. Confirm what `repositories` and `workflow_runs` offer for this and that the read uses `workflow_runs`' repository/status index and `workflow_jobs`' run/status or open-job index: no scan of `workflow_jobs`.

**5. A runner that is really idle is still released for waiting work, as today.** Settled (rule 1), GitHub `online` and not busy for the whole grace, no job it could take queued in any repository it can serve, no open job naming it, the pool has fleet work waiting. Test it: the idle runner is evicted, and its removal frees the slot as before.

**Per-run runners (#409) stay excluded** (`r.target_run_id IS NULL` stays); their own clean-up handles them. Keep #409's test for it passing.

**Siblings: the same fault may sit there.** Read each and say in the plan, per function, whether it has the fault and what is done: `evict_surplus_runner` / `surplus_runner` (rebalancing; takes `!runner.busy && active_status` with no grace at all, but excludes fleet runners and per-run runners), the excess removal in `reconcile_pool` (`if active.len() > desired { ... .filter(|runner| !runner.busy ...) .take(excess)` just before the call to `evict_idle_fleet_runner`), and `maybe_scale_down` (lowers the desired count only; check that it removes no runner). Where a path can remove a runner that is connecting or has accepted a job, apply the same settled-idle rule (DB part only: the GitHub lookup is for the fleet eviction) **unless that changes what the path is for**: an operator who lowers a pool's size still gets idle runners removed at once, and a deliberate removal is not an eviction for waiting work. Where applying it would change that or break a test of intended behaviour, leave it and write it on the PR as found and not fixed. Do not fix anything else here.

## No agent change

Hosts stay on agent v0.2.0. No change to `crates/gridops-host-agent`, no change to the agent protocol (`crates/gridops-core/src/fleet/protocol`), no new report. Everything is decided from the database and GitHub's runner API. If the Wanted list cannot be met that way, do not build: write what is missing, and stop (the operator's session posts it on #405 starting "BLOCKED").

## Query plans

Production's database is about 10 GB. Every new query on `runners` or `workflow_jobs` (including the widened macro as used in the eviction, and the organization-wide job lookup) gets an `EXPLAIN QUERY PLAN` test on a real file, in the style of #409's plan tests: it names the index used and fails on a full scan of either table. A macro used by #409's queries keeps its plan test passing.

## Tests (required; they use the real path)

Real SQLite files through `connect_database_path`, WAL, foreign keys on; no in-memory database, no mocks of SQLite. GitHub is the test file's fake (as in `start_tests.rs` / `jit_conflict_tests.rs`); add the single-runner route there. The cases of #405's table (**A, B and F**) must fail on the old code for the reason in the issue, and the test says which is which:
- **A:** a runner that needs over 2 minutes to connect: started (online by the agent) 3 minutes ago, GitHub shows it offline: not evicted; shown online, first seen listening less than the grace ago: not evicted; listening for the grace: evicted when really idle.
- **B:** a runner whose job acquisition hangs: GitHub shows it online and not busy, the job it accepted is shown `queued` in a repository other than a repository the runner is tied to (organization runner): not evicted.
- **F:** a runner that accepted a job seconds before the pass (the `in_progress` webhook not yet processed; and, in a second case, processed with `runner_name` set while `busy` has not been written): not evicted.
- A runner that never connects: kept before the registration limit, removed after it.
- A really idle runner: still evicted for waiting work, and a pass with nothing waiting evicts nothing.
- An organization runner with a job queued in another repository of the installation (kept) and with no job anywhere (evicted).
- A pool whose maximum is above what its hosts hold (its intents always wait): none of the above is broken by that.
- Two passes at once on the real file: the same runner is not removed twice, no connecting or job-holding runner is removed, and the first-seen map stays correct.
- A connecting runner at the head of the order does not hide a really idle one.
- GitHub errors or gives no id: the runner is kept.
- #409's tests (per-run runner excluded; the settled-idle macro for per-run runners) pass unchanged.
- A plan test for every new query on `workflow_jobs` or `runners`.

While working, run only the tests of the crates you change (`gridops-core`, `gridops-reconciler`); run the full configured suite where the pipeline requires it. Check `head -4 ~/.machine-state` before each build or test: YELLOW, RED or a stand-down is a pause (start nothing new, check once a minute), not a block. No repeat runs to look for flakes. Keep the environment's job and thread limits and the low CPU priority; do not set `CARGO_TARGET_DIR`.

## What was not run for real (the PR says so plainly)

The pipeline runs the tests above against a fake GitHub. It does not register a runner with GitHub, start a host agent, or contact production. Say in the PR that the GitHub single-runner lookup and what GitHub reports for a runner that is acquiring a job were taken from GitHub's documentation and the issue's log, not observed by this change. Do not run anything against GitHub for it unless the brief's author says so.

## Code to read

- `crates/gridops-reconciler/src/main.rs`: `reconcile_pool`, `evict_idle_fleet_runner`, `idle_fleet_runner_to_evict`, `IDLE_FLEET_RUNNER_TO_EVICT`, `evict_surplus_runner`, `surplus_runner`, `maybe_scale_down`, `delete_runner`, `provision`, and the existing tests of `idle_fleet_runner_to_evict` (near the end of the file) and in `per_run_runner_tests.rs` (`an_idle_per_run_runner_is_not_evicted_for_other_work`).
- `crates/gridops-reconciler/src/fleet.rs`: `follow`, `expire_registering`, `REGISTRATION_TIMEOUT_MILLIS`; `registration_cap_tests.rs`.
- `crates/gridops-core/src/per_run.rs`: `runner_is_settled_idle!`, `SETTLED_RUNNERS`; `crates/gridops-core/src/github.rs`: `runner_by_name`, `JitRunner`; `crates/gridops-core/src/db.rs`: `associate_runner_with_job`.
- `migrations/`: the runners and repositories tables and their indexes (0001, 0047, 0067, 0068).

## Rules for the change

- **The repository is public:** no production data, real machine names, site addresses or secrets in code, tests, docs, handoffs, the PR or comments. Say "production". Use made-up names (`org-a`, `repo-1`, `runner-1`) in tests.
- Never contact the live GridOps server or its database, never send it a delete, never change a live pool, budget, route or repository variable. No deploy, release or tag. Never touch the host agent, runners or containers on this or any other machine.
- The PR body: `Closes #405`; the #409 note at its top; what each Wanted item is met by; the siblings found and what was done; what is left over (rule 2) and what was not run for real; the rollback (no migration, nothing to undo; a restart restarts the grace); at deploy: nothing for an operator to do, unless the plan found otherwise; #295 and every other thing found and not fixed, listed.
- Keep the change to what the issue needs; no unrelated refactors; no change to #409's behaviour except the widening of its one macro.
