# Decisions: #405 idle eviction

## T (Phase 4, RED) — 2026-12-23T02:23:14-07:00
- **Decided:** 11 new tests, 10 of them whole reconciler passes with GitHub answering for one runner, one for the widened macro. "Listening since" is measured on tokio's clock, so the tests can let the grace pass without waiting. No answer from GitHub keeps a runner at any age, also past the registration limit. Both siblings are pinned: rebalancing takes the settled-idle rule with its grace; the excess removal keeps a runner with a job and still removes an idle one at once.
- **Assumed:** GitHub's single-runner answer has the shape of its list entries, and a runner that acquires a job may still be shown as not busy (from the issue and the brief, not observed). "Two passes at once" means two passes of one process sharing the map.
- **Hedged:** Open, and listed in the handoff: two reconciler processes at once, a runner that was online and is offline past the limit, and the OS-only meaning of "could take" over a whole organization. Query plan tests wait for Phase 6, since the SQL does not exist yet.
- **Evidence:** The core and reconciler suites (11 expected failures, no others), fmt and clippy clean. A throwaway prototype, since removed, passed all, and 16 injected faults each failed the test meant for them. The prototype shared the run's cargo target dir and left binaries cargo took for the worktree's; they were cleaned and RED confirmed again after a rebuild. See `handoff-T-red.md`.

## F (Phase 6) — 2026-12-23T02:39:03-07:00
- **Decided:** The database picks the candidates, GitHub is asked about at most 8 per pool and pass within 10 seconds, and a conditional update claims the runner before its removal. A runner once seen online that is offline must stay so for the registration limit before it is taken. Rebalancing uses the settled-idle check; the excess removal only keeps runners an open job names. The open jobs lead every new job lookup.
- **Assumed:** GitHub's single-runner answer has the fields of its list entries, and its status is "online" or "offline"; any other status keeps the runner. An organization pool serves every repository of its installation, as the queue's ownership query has it.
- **Hedged:** The grace starts only once fleet work waits, so an idle runner is released about 2 minutes later than before. GitLab fleet runners are no longer evicted. "Could take" stays OS-only over a whole organization. Two processes at once are guarded by the claim but not tested.
- **Evidence:** Core and reconciler suites pass (reconciler 230, with T's 10; per_run_runners 5, with T's 1); fmt and clippy clean on both crates. Query plans read by hand; T's plan tests are still to come. See `handoff-F.md` and `evidence.md`.

## T (Phase 7, GREEN) — 2026-12-23T03:19:00-07:00
- **Decided:** PASS, no production change. Added tests for the claim against a job arriving during the lookup, the offline rule, the bound of 8 and the query plans, and ran the two-passes test for two processes too.
- **Assumed:** F's offline rule, which keeps more runners than the brief's, is wanted: a test now pins it. GitLab fleet runners no longer being evicted is what the brief's rule for a runner without a GitHub id asks.
- **Hedged:** Left for the PR or the merge: the later #409 commits widen the same macro in another form; GitLab runners; paused or stopped runners no longer moved by rebalancing; more than 8 kept runners hide an idle one. The 10 second lookup limit has no test.
- **Evidence:** fmt and workspace clippy clean; workspace tests pass, except 14 `gridops-manager` socket tests that failed on a too long temporary directory and pass (117) with a short one; each of the injected faults failed its test. See `handoff-T-green.md`.

## R (Phase 8, combined review) — 2026-12-23T03:22:42-07:00
- **Decided:** PASS, no blocking finding and no duplication: F widened and extended the existing check and query. Five warnings for the PR or a follow-up.
- **Assumed:** The brief's "keep the runner" for a missing GitHub id is meant for GitLab fleet runners too, and its OS-only rule over a whole installation is intended.
- **Hedged:** GitLab runners not evicted; paused or stopped runners not taken by rebalancing; GitHub-hosted or approval-waiting jobs keep idle organization runners; the 10 second limit untested; no changelog entry.
- **Evidence:** Read the #405 diff, the changed code and the tests against the brief and the issue; T's runs were not repeated. See `handoff-R.md`.
