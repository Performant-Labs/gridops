# Handoff-R: Phase 8 - Never evict a runner that is still connecting or has accepted a job  (combined review)

**Date:** 2026-12-23
**Branch:** issue-405-idle-eviction
**Issue:** #405
**Diff base:** b27dab71645df6f749fa167c54e45dcd66fbe864   **Diff head:** 26d66da4eceaba4dead7a39d59323ad7bcfe0465
**Reuse map:** `docs/handoffs/0405-idle-eviction/brief.md` ("Behaviour", "Code to read")
**Handoff-T reviewed:** `docs/handoffs/0405-idle-eviction/handoff-T-green.md`
**Handoff-F reviewed:** `docs/handoffs/0405-idle-eviction/handoff-F.md`
**Operator-facing report:** none (no UI surface)
**Verdict:** PASS

The diff reviewed is #405's own (from the merge commit it starts at). The #409 commits below it are under their own review.

## Summary

PASS, with five warnings and no blocker. F extended the existing objects and built no parallel path:
`runner_is_settled_idle!` is widened, not copied (`open_job_names_runner!` is factored out of it and shared with
`RUNNERS_WITH_AN_OPEN_JOB`); the eviction's query is extended into one condition that both the pick and the claim use;
`make_room`'s settled lookup is taken out as `per_run::settled` and reused by rebalancing; `RunnerTarget`, `JitRunner`,
`installation_token` and `delete_runner` are reused. The one new file, `sightings.rs`, is the in-memory map the brief asks
for. The work matches the brief and the issue's "Wanted" list, within the limits the brief itself sets.

## T precondition

Confirmed: T reported zero blocking issues. I read the code and tests; I did not re-run T's checks.

## Findings

| # | Tag | Severity | File:line | Finding | Required change |
|---|---|---|---|---|---|
| 1 | spec | warn | `crates/gridops-reconciler/src/main.rs:1595` | A GitLab fleet runner has no `github_runner_id`, so it is never evicted now; before, an idle one was after 2 minutes. This is what brief rule 1 says ("keep the runner"), and it narrows the issue's "released for waiting work, as today". It leaves by its own wait timeout (600 s unless the pool sets another). | None before landing. Name it on the PR; follow-up if GitLab pools need their places back sooner. |
| 2 | spec | warn | `crates/gridops-reconciler/src/main.rs:1791` | Rebalancing now takes only `online` or `idle` runners (the settled-idle rule), so it no longer takes a `paused` or `stopped` one, which `active_status` still counts as holding a place. F's handoff does not say so; T's does. | None before landing. Name it on the PR as a change in what rebalancing does. |
| 3 | spec | warn | `crates/gridops-reconciler/src/main.rs:1734` | "Could take" goes by OS words only, now over a whole installation. A job labelled only `ubuntu-latest` (or `windows-latest`), or a `waiting` job held for a deployment approval, in any repository of the organization keeps every idle Linux fleet runner of an organization pool for as long as it waits. The brief asks for "the same label/OS rule as today", so this is as specified; F's known issue 4 states it in general terms. | None before landing. State these two cases on the PR; follow-up to match the pool's labels. |
| 4 | spec | warn | `crates/gridops-reconciler/src/main.rs:1608` | The 10 second lookup limit, after which a pass evicts nothing in that pool, has no test. | Follow-up: a test with a GitHub answer held past the limit. |
| 5 | drift | warn | `CHANGELOG.md` | No "Unreleased" entry, though recent fixes (#411, #407, #403) added one under "Fixed". `docs/releasing.md` puts the changelog in the version-bump PR, so this does not block. | Add a "Fixed" line (later release of idle runners, GitLab fleet runners not evicted), in this PR or at the version bump. |

## Spec compliance

| Requirement | Checked | Compliant |
|---|---|---|
| Wanted 1 / brief 1: connecting is not idle time | Grace counts from the first of an unbroken row of "online, not busy" answers; one lookup per picked runner; error, missing id, missing token or unknown status keeps; bound of 8 stated; `Mutex` map | YES |
| Wanted 2 / brief 2: a runner with a job stays | No open job of any run names it; no job it could take waits anywhere it serves; GitHub `busy` keeps; the claim asks the database again; refused removal unchanged; left-over case stated in F's known issue 2 | YES, as far as the server can know |
| Wanted 3 / brief 3: never connects, removed by the registration limit | `REGISTRATION_TIMEOUT_MILLIS` is one constant; only while fleet work waits | YES. A runner once seen online must be offline for the limit, which keeps more than the brief; F documents it |
| Wanted 4 / brief 4: organization runners | Jobs of every repository of the pool's installation; open-job partial index leads, runs read by primary key | YES (finding 3) |
| Wanted 5 / brief 5: a really idle runner is released | Tested; about 2 minutes later than before | YES for GitHub runners (finding 1) |
| Wanted 6: tests | A, B, F, never connects, idle, organization, two passes and two processes, head of order, errors, plan tests | YES |
| Widened macro, per-run meaning kept | Second branch is behind `target_run_id IS NULL`; #409's tests change only in two helpers' visibility | YES |
| Siblings | `evict_surplus_runner` filtered; excess removal keeps a runner with a job; `maybe_scale_down` removes none; rotation and host wind-down listed as found, not fixed | YES |
| No migration, no agent or protocol change | Diff holds neither | YES |
| Public repository: no private names or data | Searched the #405 handoffs and new source files | YES |

## Quality audit

| Area | Result | Notes |
|---|---|---|
| API consistency | N/A | No route or response change; `GitHubClient::runner` follows its neighbours |
| Error handling | PASS | Every "cannot tell" keeps the runner and logs a warning |
| UI/UX match to spec | N/A | No UI |
| Accessibility | N/A | No UI |
| Architecture gate | PASS | No duplication; one drift warning (5) |
| Code organization | PASS | See advisory note on the test-only function |
| Security | PASS | No new input or route; no token logged |
| Performance | PASS | Installation tokens are cached, so one request per lookup; new job reads walk the open jobs only |
| Visual regression | N/A | No UI |
| Naming consistency | PASS | |
| Test quality | PASS | Whole passes on a real database file; each test names one behavior; T showed injected faults failing; the plan tests are required by the brief |

## Visual diff results (visual / web projects only)

N/A: `uiSurface: false`.

## Scope check

Exactly the phase scope. The two extractions (`per_run::settled`, `registration_target`) serve the change. The `tokio`
`test-util` feature is a development dependency only.

## Advisory notes

- **PR body.** Besides findings 1 to 3, the brief asks for: the #409 note at the top, the left-over case (F's known issue
  2), that the real GitHub was not asked, the rollback, rotation and host wind-down as found and not fixed, and the
  follow-up for a never-connecting runner while nothing waits.
- **Restart and expiry.** After a restart, or 2 hours with no lookup (`sightings.rs:27`), a runner once seen online and
  now offline counts as never connected and is taken at the first lookup once older than 10 minutes, if no database
  condition keeps it. F's known issue 3 names the restart only.
- `idle_fleet_runner_to_evict` is `#[cfg(test)]` in `main.rs`, kept so that older tests read the first candidate. They test
  the database's pick, not the eviction.
- **Coming merge with #409.** As T notes, later #409 commits widen the same macro in another form. Keep one widening, and
  keep a per-run runner's jobs read by run.
