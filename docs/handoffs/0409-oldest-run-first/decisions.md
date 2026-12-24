# Decisions: #409 oldest run first

## T (Phase 4, RED) — 2026-12-23T00:07:16-07:00
- **Decided:** 31 new tests, most of them whole reconciler passes read through the registrations GitHub received, plus the three pinned upgrade tests. Fixed names: `per_run_runners`, `target_run_id`, `target_run_label`, `runners_target_run_idx`, `perRunRunners`. The last column is an addition to the brief: the label has to survive until a machine's runner is registered or retried. Runners on the way count per run and label, not per run alone, or a job can wait for ever. A pool must not keep plain warm runners because of per-run demand.
- **Assumed:** Grace periods are under 10 minutes. A row left by a restart is ended within 20 minutes. Dropping a pool's surplus after per-run work counts as "no warm runners for per-run labels".
- **Hedged:** The order when an older run also has a newer job has two readings in the issue; no test decides it. Query plan tests wait for Phase 6, since the SQL does not exist yet. A fleet pool of repositories and token registration on a machine are not covered. A job GitHub gave to a runner without saying so anywhere cannot be tested.
- **Evidence:** The three crates' suites (34 expected failures, no others), fmt and clippy clean. A throwaway prototype, since removed, passed all but the OpenAPI test, and 11 injected faults each failed the test meant for them (the two-pass test only after it was repaired). See `handoff-T-red.md`.

## F (Phase 5, implementation) — 2026-12-23T01:04:00-07:00
- **Decided:** One core module (`per_run.rs`) holds the label parser, the SQL that recognises a run's own label, the count and the safety predicate. A run label counts only when it is the job's one label besides the system labels. Ownership and the choice of the next runner share one order (`Turn`), which each pool applies for itself, so a pool with the setting on and one with it off can share a label. A run's age is its oldest waiting job's; a plain job counts by its own age. The pool's desired count is split in each pass: per-run runners are added on top and never turn into plain ones. An idle plain runner no job needs gives up its place to a waiting run, even one of the minimum. Per-run jobs pass over a pool whose circuit is open while another has room. One grace period, 2 minutes; with the setting off it is the pool's idle timeout. #405 stays out.
- **Assumed:** `registered_at` is close enough to when a runner began to listen. One pool does not get both kinds of jobs so heavily that dropping its warm plain runners while runs wait matters. The scope cap does not apply: the brief fixes one PR and T's suite covers all of it.
- **Hedged:** GitHub, the manager and the machines were stubs in the local run. A job raised by a webhook and cancelled before the next pass can still leave one plain runner until the idle timeout. With lost webhooks one runner too many can start; it goes after the grace period.
- **Evidence:** The core, reconciler and API suites pass with T's 34 tests, fmt and workspace clippy are clean, `EXPLAIN QUERY PLAN` for every new query uses an index, and `local-run.py` took the real binaries through six scenarios. See `handoff-F.md` and `evidence.md`.

## T (Phase 7, verify) — 2026-12-23T02:08:00-07:00
- **Decided:** BLOCK. `make_room` removes a plain runner that an open job names, because the safety predicate's job check is empty for a runner without a run. The setup document also lacks the manual-mode pool, where a per-run job waits for ever. Added the plan, parser, open-circuit, fleet-insert and pool-action tests; `switch()` now requires the setting.
- **Assumed:** A plain runner named by a job but not marked busy can occur, as #405 describes for idle runners.
- **Hedged:** The early drop of warm plain runners by `plain_share` comes from reading the code and has no test. The web job and the OpenAPI lint were not run (no `node_modules`).
- **Evidence:** F's suite passes as committed. With the new tests the workspace has 1777 passing and 1 failing; fmt and clippy are clean; `local-run.py` shows 0 problems over six scenarios; a two-line prototype made the failing test pass and was removed. See `handoff-T-green.md`.

## F (Phase 6, rework after T-green) — 2026-12-23T02:28:00-07:00
- **Decided:** The safety predicate checks a plain runner against every open job, and a per-run runner against its run's, so `make_room` keeps a runner a job names. The setup document requires autoscaling on for every pool with the label and lists the manual-mode pool as a way to wait. The Queued jobs and run page texts are not changed: the document says they are wrong for this case. `plain_share` stays as it is.
- **Assumed:** The open jobs stay few enough to walk once per idle runner considered; they have a partial index.
- **Hedged:** A job of another organization's runner with the same GitHub id can keep an idle plain runner while that job is open. The local run was not repeated.
- **Evidence:** Core, reconciler and API suites: 1326 passed, 0 failed, with T's failing test now passing and the plan tests unchanged. fmt and workspace clippy are clean. See `handoff-F.md`.

## T (Phase 7, verify, round 2) — 2026-12-23T03:19:26-07:00
- **Decided:** PASS. Both findings of the first round are fixed. Added a case to the eviction test (F's second condition had none) and a manual-pool case to the Overview test. No production code changed.
- **Assumed:** The open jobs stay few enough that walking them once per idle per-run runner costs nothing that matters; the round 2 predicate no longer searches by the run's index.
- **Hedged:** The web job and the OpenAPI lint were not run (no `node_modules`). The 14 manager tests that failed under the leak check, on a socket path too long, were rerun without it. The manual-pool case was not fault-checked.
- **Evidence:** Workspace: 1764 passed under the leak check, the other 14 in the manager's 117 without it. Core, reconciler and API with this round's test changes: 1326 passed, 0 failed. fmt and clippy clean; `local-run.py` 23 runners, 0 problems; the documented switch-on commands ran against a local API. See `handoff-T-green.md`.

## R (Phase 8, combined review) — 2026-12-23T03:28:56-07:00
- **Decided:** REWORK (production). No parallel path. Two blocking findings: a pool can exceed its maximum (`max_count = 0` included) through `make_room` and the start cap, and a full pool with a plain job waiting writes an autoscale audit on every pass. Six warnings.
- **Assumed:** More runners in service than the maximum happens when an operator lowers it; that case is in the brief's "keeps each maximum".
- **Hedged:** The suites were not rerun. The warnings on mixed system labels and on recorded machine starts come from reading the code.
- **Evidence:** Throwaway probes on a copy of the tree, removed afterwards: three per-run runners in service with `max_count` 0 and 1; one more autoscale audit on each of six passes. See `handoff-R.md`.

## F (Phase 6, rework after R) — 2026-12-23T04:00:45-07:00
- **Decided:** A pool above its maximum makes no room and starts nothing until the existing removal has brought it down. An autoscale event and audit are written only when the pool's whole stored count rose in the pass, with that count's numbers. The API's `reconcile` leaves per-run runners out of the count it fills; `scale` keeps meaning all the pool's runners, as the web app shows and sends it. The run's page gives the true reason for a per-run job only a manual pool matches. The safety predicate has one form per kind of runner. Mixed system labels and prioritised repositories are documented, not changed.
- **Assumed:** A rise of the plain share that leaves the whole count as it was needs no record.
- **Hedged:** The new behaviour has no committed test yet: T adds them. My throwaway tests passed on the new code and were not run on the old. The local run was not repeated.
- **Evidence:** 1326 passed, 0 failed in the core, reconciler and API suites, fmt and workspace clippy clean. See `handoff-F.md`.

## T (Phase 7, verify, round 3) — 2026-12-23T04:58:00-07:00
- **Decided:** PASS. R's two blocking findings are fixed. Added the tests F listed, a cross-host count test and a draining test, and tightened the plan test so a per-run runner's job check must search its run's jobs. No production code changed.
- **Assumed:** One machine beside the built-in host is enough for "several hosts", since the count has no host dimension.
- **Hedged:** The web job and the OpenAPI lint were not run (no `node_modules`). The 14 manager tests that fail under the leak check, on a socket path too long, were rerun without it.
- **Evidence:** Core, reconciler and API: 1332 passed, 0 failed. Workspace: 1770 passed under the leak check, the other 14 in the manager's 117 without it. fmt and clippy clean; `local-run.py` 23 runners, 0 problems; every new test failed with its behaviour removed. See `handoff-T-green.md`.

## R (Phase 8, combined review, round 2) — 2026-12-23T05:12:00-07:00
- **Decided:** REWORK (production). Both earlier blocking findings are fixed. One new blocking finding: the start list is cut to the free places before the starts are tried, so a run the pool can't serve for now keeps younger jobs, plain ones too, from starting. Two warnings, both already answered on `issue-409-prep`.
- **Assumed:** A Tart agent out of reach on a pool with both providers is a case the pool has to serve through, as the pass code says.
- **Hedged:** The same fault for a pool with a machines platform comes from reading the code. The whole suite was not rerun.
- **Evidence:** Probes on a scratch copy: no Linux runner behind an older macOS per-run job (one with a plain macOS job); a warm pool left at 0 for four passes; the prepared four-pool autoscale tests pass; the prepared plan test fails with `SCAN taken` under contrived statistics. A prototype fix passed the 230 reconciler tests. See `handoff-R.md`.

## F (Phase 6, rework after R, round 2) — 2026-12-23T05:37:34-07:00
- **Decided:** The pass counts places down as runners start instead of cutting the start list. A full pool gives up a warm runner only for a run whose runner can start now, one place at a time. A run whose only host provider is out of reach no longer defers its pool. The index fix of `issue-409-prep` is taken word for word. The six requirements added to the brief during this round are left for the next one, since T writes their failing tests first.
- **Assumed:** A machine that is online but full can still be worth a warm runner's place, because that runner may be on it.
- **Hedged:** The new behaviour has no committed test yet. A refused or held-back start still ends the pass for the whole pool. The local run was not repeated.
- **Evidence:** 1332 passed, 0 failed in the core, reconciler and API suites; fmt and workspace clippy clean. Four throwaway probes pass on the new code and fail on the old; the prepared tests pass. See `handoff-F.md`.

## T (Phase 7, verify, round 4) — 2026-12-23T06:49:54-07:00
- **Decided:** BLOCK. F's round-4 fix holds and has tests; the requirements added to the brief (six faults, two named conditions, the warm-runner rule) are not implemented and now have failing tests. Two existing tests keep their request queued on a full machine, not a draining one. Two tests now state that the desired count means plain runners. A queued request with no placement is not counted as a runner in the maximum condition. The full-machine eviction test holds only the release, since the freed place goes to the pool's own earlier request.
- **Assumed:** Ten minutes is tested as 9 minutes held and 11 given up. A machine's runner limit is its resource domains; no other per-machine runner count was found in the migrations.
- **Hedged:** The warm-runner tests were not checked against a prototype. That plain runners exceed a maximum under two passes without this change is from reading the code. The local run's `lost` scenario, the web job and the OpenAPI lint were not run.
- **Evidence:** 20 tests fail, each on its own behaviour; workspace 1792 passed and 18 failed before the warm-runner tests, reconciler 237 passed and 17 failed after; fmt and clippy clean; `local-run.py` five scenarios, 22 runners, 0 problems; the four probe tests fail without round 4. See `handoff-T-green.md`.

## T (Phase 7, verify, round 4, repeated stage) — 2026-12-23T07:11:00-07:00
- **Decided:** BLOCK, the same as the run before. The tests and their scope stand; none was rewritten. One sentence of `evidence.md` about what `scale` counts was corrected for decision 1.
- **Assumed:** Production code is as the previous run of this stage saw it, so its workspace run, local run and round-4 revert checks still hold.
- **Hedged:** Those three were not repeated, nor was the prototype; the warm-runner tests were never checked against one.
- **Evidence:** Core, reconciler and API: 1342 passed, 20 failed (the intended ones), 8 ignored; fmt, clippy and the OpenAPI parse clean. No test log was kept. See `handoff-T-green.md`.

## F (Phase 6, rework after T, round 5) — 2026-12-23T08:05:00-07:00
- **Decided:** The six faults are fixed together, with the desired count meaning plain runners everywhere. One SQL rule says when a run's runner is on the way, so a silent machine stops counting everywhere at once. A pool has one start request waiting per platform for its runs, and a later turn gives way to an earlier one. A refused start blocks its provider for the pass; the wait is recorded once, without a pause if anything started. Every insert of a new runner checks the pool's maximum, the API's too. The warm-runner rule is a second step after today's query and stays in this change.
- **Assumed:** A runner's place in the queue is the last job of its run that it covers. An open circuit with no retry time is one that waits for a Mac slot. A start that waits only for another prepare needs no room freed.
- **Hedged:** The built-in Mac has no ten-minute limit. One waiting request per platform can start a run's runner a pass later in a pool with several machines. The new behaviour listed under "Tests that look wrong" has no committed test. The `lost` scenario, the web job and the OpenAPI lint were not run.
- **Evidence:** T's 20 failing tests pass, unedited, with the rest of the core, reconciler and API suites; fmt and workspace clippy clean; `local-run.py` five scenarios, 22 runners, 0 problems. A probe with plain runners only and two passes at once starts 4 runners at a maximum of 3 without the insert guard, and 3 with it. See `handoff-F.md`.

## T (Phase 7, verify, round 5) — 2026-12-23T08:41:06-07:00
- **Decided:** BLOCK. Round 5 holds, but the brief's "Read this before you finish" asks for the silent-machine rule, B2 and B3, which are not in it. Their tests are written first: rules 1 to 9, 11, 12, a plan test, B2, one test of the old eviction rule for B3, and the plain-only test of two passes at once. Three warm-runner tests are removed. No production code changed.
- **Assumed:** Setting a placement's state and a machine's epoch directly stands for what the pass and a recovery do.
- **Hedged:** `local-run.py` was not run (the machine sentinel was YELLOW after the tests). Three results differ from the reviewer's expected ones (test 6, test 8's late case, B2's order of pools); the handoff says why.
- **Evidence:** Core, reconciler and API: 1361 passed, 13 failed (the intended ones), 8 ignored; fmt, clippy and the OpenAPI parse clean; both two-pass tests fail with the insert guard removed. No test log was kept. See `handoff-T-green.md`.

## F (Phase 6, rework after T, round 6) — 2026-12-23T10:18:32-07:00
- **Decided:** The silent-machine rule, B2 and B3 are built. A pool's room has one number for plain jobs and one for runs; a runner's place follows its placement until the machine proves it gone; a place that is coming back starts no run and costs no second warm runner. The unproven placements are read only when a per-run job waits or a runner for a run has existed. R1 and R2 of the separate review are left open, because the brief wants their failing tests first.
- **Assumed:** A recovered machine either has no work authority yet or has delivered its inventory; the state in between, which the earlier-epoch test sets, does not occur.
- **Hedged:** R1 and R2 are real and make a run wait without limit, so this round is not ready to merge. The change to the room read came after the reviewer's reading. S1, S5, the `lost` scenario, the web job and the OpenAPI lint are not done.
- **Evidence:** Core, reconciler and API: 1371 passed, 3 failed, 8 ignored; the three pass, or behave as the rule says, with their setup corrected in a scratch copy. fmt and workspace clippy clean; `local-run.py` five scenarios, 22 runners, 0 problems. See `handoff-F.md`.

## T (Phase 7, verify, round 6) — 2026-12-23T11:05:06-07:00
- **Decided:** BLOCK. Round 6 holds, but the separate review's R1, R2 and small items are open. Their tests are written first. F's three wrong tests were wrong and are repaired. The only edit in a production file is a `#[cfg(test)]` module declaration for the plan test of `pool_room!`.
- **Assumed:** A plain request queued before a run arrives may take a freed place when nothing is stuck, as the review says.
- **Hedged:** The throwaway fix that showed the new tests can be met was not run against the whole suite. The `lost` scenario, the web job and the OpenAPI lint were not run. My round 5 claim that the places plan test failed on the plan was wrong.
- **Evidence:** Core, reconciler and API: 1375 passed, 8 failed (the intended ones), 8 ignored; fmt, clippy and the OpenAPI parse clean; `local-run.py` five scenarios, 22 runners, 0 problems; the plan tests and the one-warm-runner test fail under their mutations. No test log was kept. See `handoff-T-green.md`.

## F (Phase 6, rework after T, round 7) — 2026-12-23T12:19:18-07:00
- **Decided:** R1, R2, the paused machine, S1 and S5 are fixed. While a run waits, plain runners behind it start only where another place is left, and plain requests that would take its place are withdrawn as soon as it waits. A pool above its maximum only because of stuck runners gives up warm runners one at a time. New: an idle plain runner on a machine that answers but has no work authority leaves no room for a run, or the run would wait in that pool for as long as the machine is paused.
- **Assumed:** A machine without work authority for a few seconds, as on a reconnect, may send a run to another pool for that pass. A plain request for another platform is worth starting while a run waits only if that platform is behind.
- **Hedged:** The paused-machine rule, the second platform under S1, the quiet passes while a run waits and S5 with an uncounted failure have no committed test. The `lost` scenario, the web job and the OpenAPI lint were not run.
- **Evidence:** Core, reconciler and API: 1383 passed, 0 failed, 8 ignored, with T's 8 failing tests unedited; fmt and workspace clippy clean; `local-run.py` five scenarios, 22 runners, 0 problems. Throwaway tests covered the first three hedged cases; without the paused-machine rule the first of them fails. No test log was kept. See `handoff-F.md`.

## T (Phase 4, RED, fresh run) — 2026-12-23T13:01:00-07:00
- **Decided:** The RED is valid. Three tests for B1 and one for M1, all in the reconciler. One goes beyond the brief's list: a place held by an idle runner on a silent or paused machine, since the rule names it. The stand-in manager's slot report now agrees with its admissions, so that a fix may read either.
- **Assumed:** A row removed eleven minutes ago on a machine silent for eleven minutes stands for a stuck runner, as in the committed tests.
- **Hedged:** What the M1 fix does to a pool's place in the Mac's line is not pinned. The core and API tests were not run, since nothing there changed.
- **Evidence:** Reconciler: 273 passed, 4 failed (the new ones); fmt and clippy on the reconciler clean; a rough fix in a scratch copy, since deleted, passed all four and the other per-run and start tests (81). See `handoff-T-red.md`.

## F (Phase 6, fresh run, round 1) — 2026-12-23T13:52:58-07:00
- **Decided:** B1 and M1 are fixed together. A run waits for a place, or costs a warm runner, only where one can still come free: the room for runs without counting busy runners. In a full pool the built-in host is asked for admission first, and the warm runner goes only once it has said yes, so the pool also keeps its place in the Mac's line. The rule covers Docker as well as the Mac. A run whose Mac is full holds no place while it waits.
- **Assumed:** A busy runner on a machine that is heard from ends and gives its place back, also on a paused one. One on a silent machine does not.
- **Hedged:** Five behaviours of this round have no committed test; each passed a throwaway one. A platform that runs on machines and on the built-in host still takes a full machine for a ready one, which is older and only documented. The `lost` scenario, the web job and the OpenAPI lint were not run.
- **Evidence:** Core, reconciler and API: 1387 passed, 0 failed, with T's four failing tests unedited; fmt and workspace clippy clean; `local-run.py` five scenarios, 22 runners, 0 problems. No test log was kept. See `handoff-F.md`.

## T (Phase 7, verify, fresh run) — 2026-12-23T14:46:00-07:00
- **Decided:** PASS. B1, M1 and `235bfe0` hold. Nine tests were added for the behaviours without one, with one switch in the stand-in manager. The churn left where a Mac machine and the built-in Mac are both full is reported and does not block: it is outside the sequence the brief names, it is bounded by the queue timeout, and the run is served.
- **Assumed:** M1 means the built-in case the review traced and the brief's required test names.
- **Hedged:** M1's wording also fits the both-full case, where the warm runner is still replaced about every ten minutes. The `lost` scenario, the web job and the OpenAPI lint were not run. The leak check gave no verdict, since `gridops-manager` fails under the run's long temp path.
- **Evidence:** Workspace: 1825 passed, 14 failed (`SUN_LEN`), 11 ignored; manager alone 117 passed; reconciler on the final tests 286 passed; fmt, clippy and the OpenAPI parse clean; `local-run.py` five scenarios, 22 runners, 0 problems; each new test fails with its behaviour removed. See `handoff-T-green.md`.

## R (Phase 8, combined review, fresh run) — 2026-12-23T14:55:00-07:00
- **Decided:** REWORK (production). No parallel path. B1 and M1 hold. One blocking fault, new in this round: with a warm runner in a full pool, an older plain job bound for a fleet machine is passed over by a younger run for the built-in host, because only the built-in route honours `makes_way`. Two warnings, both already noted by T.
- **Assumed:** A pool with Linux on machines and macOS on the built-in host is a configuration to serve, as the committed tests use it.
- **Hedged:** The `HostFirst` fallback to a machine comes from reading the code. The suite was not rerun, and code unchanged in this run was not re-audited line by line.
- **Evidence:** A probe with whole passes on a scratch copy, since removed: on the head, no runner for the older plain job and one for the run over 3 passes; with the production files of 434c07a, the reverse. See `handoff-R.md`.

## F (Phase 6, fresh run, round 2) — 2026-12-23T15:38:00-07:00
- **Decided:** R's finding 1 is fixed on every machine route. The warm runner goes for an older plain job only if one of its machines can take the start, or once the built-in host has admitted it. If neither can, the run behind goes on, as the document already says for runs. Giving the runner up before every machine start was not chosen: it would cost a warm runner for a request that only waits.
- **Assumed:** An older plain job that can't start now may be passed by a run that can, since it keeps its turn.
- **Hedged:** The change has no committed test yet. A warm runner on the full machine itself and the guard against giving up a second one were not tried. That R's finding 3 ends at the next pass comes from reading. `local-run.py`, the web job and the OpenAPI lint were not run.
- **Evidence:** Core, reconciler and API: 1396 passed, 0 failed, 8 ignored, after cleaning a stale test binary; fmt and workspace clippy clean. A throwaway test with whole passes gives the place to the run on the committed code and to the older plain job with this change, in the four cases where that job can start. See `handoff-F.md`.

## T (Phase 7, fresh run, round 2) — 2026-12-23T16:14:28-07:00
- **Decided:** PASS. One table-driven whole-pass test added for R's finding 1 and the cases F listed. No production code changed.
- **Assumed:** A plain job whose machines can't take it, with no Docker on the built-in host, may be passed by a run that can start, as the document says.
- **Hedged:** The guard against a second warm runner and a warm runner on the full machine have no test. What is said on R's finding 3 comes from reading. The web job, `redocly lint` and the `lost` scenario were not run.
- **Evidence:** Workspace under the leak check: 1849 passed, 0 failed, 11 ignored; fmt and clippy clean; real run 22 runners, 0 problems. The new test fails with the production files of 359523a, and with any warm runner given up for a machine start. See `handoff-T-green.md`.

## R (Phase 8, combined review, fresh run, round 2) — 2026-12-23T16:20:00-07:00
- **Decided:** PASS. The blocking fault of round 1 is fixed on every machine route, with no parallel path. Two warnings: M1 where a Mac machine and the built-in Mac are both full, and two branches of the fix without a test. Round 1's finding 3 is withdrawn.
- **Assumed:** T's test results stand for the head reviewed.
- **Hedged:** Nothing was rerun or probed (machine sentinel YELLOW). That the run still gets the place when an older plain request waits, and that finding 3 ends at the next pass, come from reading. Code unchanged since earlier rounds was not re-audited line by line.
- **Evidence:** Read of 293d217..87ac965 and the routes of `provision`; migration 0068 sha256 matches; a trial merge with `origin/master` conflicts. See `handoff-R.md`.
