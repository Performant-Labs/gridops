# Handoff-R: Phase 8 - Start the oldest waiting run first, with runners registered for one run  (combined review)

**Date:** 2026-12-23
**Branch:** issue-409-oldest-run-first
**Issue:** #409
**Diff base:** 158b5c19704bd9e78a9b6666f98508b9fae65282 (where #409 starts)   **Diff head:** fa5587f98e2ee3418ab5eeaf6212f748bbf30d7a
**Reuse map:** `docs/handoffs/0409-oldest-run-first/brief.md` (the code map in "Behaviour" and "Code to read")
**Handoff-T reviewed:** `docs/handoffs/0409-oldest-run-first/handoff-T-green.md`
**Handoff-F reviewed:** `docs/handoffs/0409-oldest-run-first/handoff-F.md`
**Verdict:** REWORK

## Summary

F extended the objects the brief named: the two matchers, the one ownership order, both reconciler inserts, the fleet
retry, `cancel_queued` and the eviction query. I found no parallel path. The work does not yet match the spec in two
places, both where the new per-run share meets the pool's maximum. A pass can start runners beyond the maximum,
`max_count = 0` included, and a full pool with a plain job waiting writes an autoscale audit on every pass. I confirmed
both with throwaway probe tests on a copy of the tree, removed afterwards.

The third insert (the API's `provision`) is as the operator asked: the statement is unchanged but for a comment, it
names no run, registers the pool's plain labels, keeps its `WHERE EXISTS` guard and the 409, and has a test.

## T precondition

Confirmed: the second T-green round reports zero blocking issues.

## Findings

| # | Tag | Severity | File:line | Finding | Required change |
|---|---|---|---|---|---|
| 1 | spec | block | `crates/gridops-reconciler/src/main.rs:1157-1168` | **A pool exceeds its maximum.** When more runners are in service than `max_count` (an operator lowered it), `room` saturates to 0, every per-run start counts as "without room", `make_room` removes that many idle plain runners and `starts.truncate(room + made)` starts the same number again. Probe: three idle plain runners, then `max_count` 0 (and 1) with three per-run jobs waiting: three per-run runners in service after one pass, both times. The brief: "A pool with `max_count = 0` starts nothing, as today", and each pool keeps its maximum | Make room, and start, only what leaves the pool within `max_count` after the removals. For example, while in service is above the maximum, make no room and let the excess-removal path bring the pool down first. Add the test |
| 2 | spec | block | `crates/gridops-reconciler/src/per_run.rs:81`, `crates/gridops-reconciler/src/main.rs:1124-1135`, `:1496-1520` | **An autoscale event and audit on every pass.** The stored count is capped at the maximum, so in a full pool it cannot hold the plain share plus the per-run share. The next `plain_share` subtracts the whole per-run share, `maybe_scale_up` raises the plain share again and writes "Autoscale requested" to `runner_events` and `audit_events`. Probe: a pool of 2 with two per-run runners and one plain job waiting gave 1 to 6 audits over 6 passes, stored count 2 throughout; with no plain job, none. A full pool with plain jobs waiting is the normal state while both label kinds are in use, so a large database grows with no end | A pass that leaves the stored count as it found it writes no autoscale event or audit. Add the test: count both over several passes of a full pool |
| 3 | spec | warn | `crates/gridops-core/src/per_run.rs:144-160` | The run's waiting jobs and runners are counted by label only, while a job may add system labels to its run label. A run with `[label, X64]` and `[label, ARM64]` jobs can keep an idle runner of one architecture that covers the job of the other for ever (read from the code, no test). The label contract says the run label is the only one, so this is outside it | Follow-up, or say in `docs/per-run-runners.md` that the jobs of one run and label must ask for the same system labels |
| 4 | spec | warn | `docs/per-run-runners.md` | A pool's prioritised repositories have no effect on the order of per-run runs. The brief's order does not include them, but the document does not say so | Say it in the document and the PR body |
| 5 | spec | warn | `crates/gridops-api/src/resources.rs:5681` | For a per-run job that only a manual pool matches, the API says it waits for one of the pool's runners to be free, which is untrue. The text is built by the server, so correcting it there needs no UI part (the web hint in `queued-jobs.tsx` is separate) | Follow-up; at least keep it in the PR body, as F proposes |
| 6 | drift | warn | `crates/gridops-api/src/resources.rs:4832` | `desired_count` now includes per-run runners, and only the reconciler splits it. The API's `reconcile` action can start a plain runner for a per-run runner that has just finished, and `scale` counts per-run runners in the number the operator asks for | Follow-up: split the count in the API's action as the reconciler does |
| 7 | drift | warn | `crates/gridops-core/src/per_run.rs` (`runner_is_settled_idle!`) | For per-run runners the job check now walks every open job instead of searching the run's index (T's advisory). Bounded by the partial index | Follow-up: one predicate per kind of runner |
| 8 | spec | warn | `crates/gridops-reconciler/src/per_run_runner_tests.rs` | The brief's required case "several hosts" has no test. The insert's count has no host dimension, so the risk is low | Follow-up, or add it while repairing findings 1 and 2 |

## Spec compliance

| Requirement | Compliant | Note |
|---|---|---|
| Label contract: last `--run-`, own run id, one parser, SQL and Rust on one table | YES | System labels beside the run label are also accepted (finding 3) |
| Runner registered with the per-run label only, on the built-in host, token registration and a machine | YES | No catch-all, no pool label; names keep the pool's name |
| Setting off serves per-run jobs; no per-run labels means behaviour as before | YES | Read from the code and held by the mixed plain-only test |
| Order: merge queue by event, priority window, then age; one order for plain and per-run | YES | On machines the order applies when a start is recorded; a recorded start keeps its place (read from the code) |
| Count per run across pools and passes, in the insert statement; #402 guard | YES | Per run and label, a justified change |
| The third insert (API) and the fourth (retry) | YES | API: plain, no run id, 409 kept. Retry: copies run and label, or `RunNeedsNoRunner` |
| Clean-up never removes a connecting or job-holding runner | YES | GitHub's refusal stays the last line |
| #405 left out; per-run runners excluded from today's eviction | YES | |
| Each pool keeps its maximum; `max_count = 0` starts nothing | NO | Finding 1 |
| Migration adds columns and an index only; plan tests | YES | |
| Document with switch-on, switch-off, waiting table, rollback; CHANGELOG | YES | Finding 4 |

## Quality audit

| Area | Result | Notes |
|---|---|---|
| API consistency | PASS | `perRunRunners` is set, read, kept and audited like `chooseFirst` |
| Error handling | PASS | |
| UI/UX match to spec | N/A | `uiSurface: false` |
| Accessibility | N/A | |
| Architecture gate | PASS | No duplication; drift is findings 6 and 7, both warn |
| Code organization | PASS | New modules hold only what no existing function did |
| Security | PASS | A job can name only its own run; the merge-queue tier reads the event, not the branch |
| Performance | FAIL | Finding 2: rows written on every pass |
| Visual regression | N/A | |
| Naming consistency | PASS | |
| Test quality | PASS | Behaviour-level tests on real database files; gaps are findings 1, 2 and 8 |

## Scope check

The scope is the brief's. The branch also carries #402's commits against `master`; the PR body has to say so and name
`158b5c1` as the point where #409 starts.

## Rework (REWORK only)

Rework kind: production
Files:
- crates/gridops-reconciler/src/main.rs
- crates/gridops-reconciler/src/per_run.rs
- crates/gridops-reconciler/src/per_run_runner_tests.rs

## Advisory notes

- `plain_share` can drop warm plain runners above those in service early, never below the minimum (known to F and T).
  Whoever reworks finding 2 is in the same function.
- I did not rerun the suites; T's results stand. The web job and the OpenAPI lint are left to CI, as T says.
