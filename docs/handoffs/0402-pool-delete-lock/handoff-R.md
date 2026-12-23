# Handoff-R: Phase 7 - Delete a runner pool in short batches and index the lookups its deletion makes  (combined review)

**Date:** 2026-12-22
**Branch:** issue-402-pool-delete-lock
**Issue:** #402
**Diff base:** 872975e3668911fe442d4bf52941f63bb9e7f6f6   **Diff head:** a3e8152b2a08e54c0521dc5cb78fc154a32b65b0
**Reuse map:** `docs/handoffs/0402-pool-delete-lock/brief.md` ("Code to read": extend `delete_pool`, follow the batching pattern of `retention.rs`)
**Handoff-T reviewed:** `docs/handoffs/0402-pool-delete-lock/handoff-T-green.md`
**Handoff-F reviewed:** `docs/handoffs/0402-pool-delete-lock/handoff-F.md`
**Operator-facing report:** none (`uiSurface: false`)
**Verdict:** REWORK

## Summary

REWORK for one blocking finding. F extended the existing objects and built no parallel path: `delete_pool` is
batched in place with `retention`'s batch size and pause, and the agent log prune goes through `delete_in_batches`.
The batching, indexes, API contract and resume behaviour match the brief. One acceptance criterion is not met:
"Nothing may start new work (placements, runners) for a pool in `deleting`". A reconciler pass that loaded the pool
before the delete request can still start a runner for it.

## T precondition

Confirmed: `handoff-T-green.md` reports no blocking issues. No build or test was run in this review; T's results are
taken as reported. The finding below was established by reading the code.

## Findings

| # | Tag | Severity | File:line | Finding | Required change |
|---|---|---|---|---|---|
| 1 | spec | block | `crates/gridops-reconciler/src/main.rs:2541` (inserts at `main.rs:2725` and `crates/gridops-reconciler/src/fleet.rs:310`) | A pass loads every pool once (`load_pools`) and handles them in turn. `provision` and both runner inserts use that loaded copy (`paused=false`, old state) and never look at the pool again; admission through the manager does not read the pool row. A pool marked `deleting` during the pass can still get a new runner. On the built-in host this is a real container and a CI registration. It is also likely in that window: the deletion removes the pool's runners, the pass reads runners and `desired_count` fresh, sees a shortfall and replaces them. The deletion then drops the new row without `delete_runner_resources`, and the orphan container sweep removes only stopped containers. F guarded the state writes of such a pass, not the starts. The race predates this change, but the brief makes it an acceptance criterion, and `docs/fleet-api.md` and the CHANGELOG now promise no new runners. | Make both runner inserts conditional on the pool still existing and not being `deleting`, in the insert statement itself (for example `INSERT INTO runners (...) SELECT ... WHERE EXISTS (SELECT 1 FROM runner_pools WHERE id=? AND state!='deleting')`). When no row is inserted, start nothing: release the capacity lease on the host path, submit no intent on the fleet path. Add a test: load the pool, mark it `deleting`, run the start, assert no runner row and no manager start. |
| 2 | spec | warn | `crates/gridops-api/src/fleet/profiles.rs:97` and `:163` | `docs/fleet-api.md:444` says editing a pool in `deleting` is refused with `409`, but the fleet profile and capacity `PUT`s have no such check and answer as usual. No work starts from them (admission refuses, the reconciler does not load the pool). | Follow-up, or along with finding 1: refuse both while `deleting`, or narrow the sentence in the docs. |
| 3 | spec | warn | `crates/gridops-api/src/resources.rs:2942` | The runner actions `start`, `resume` and `restart` do not look at the pool's state, so a stopped or paused persistent runner of a `deleting` pool (an interrupted deletion) can be put back to work. Unchanged behaviour. | Follow-up: refuse those three actions for a runner of a `deleting` pool. |
| 4 | duplication | warn | `crates/gridops-core/src/fleet/targets.rs:836` | `LIVE_WORKLOADS` restates the finished placement states as string ranges instead of using `live_placement!`, whose comment calls itself the one list every liveness check shares. The two agree today; no test pins that. A finished state added to the macro alone would make such pools undeletable. | Follow-up: a test that compares both over every placement state, or a note on the macro that names this second copy. |

## Spec compliance

| Requirement | Compliant | Notes |
|---|---|---|
| Small batches, each its own short transaction, pool `deleting` until the last | YES | At most 500 rows per transaction, ends early after 100 ms, pause at least as long as the hold. |
| Children before parents; cascades included; pool row last | YES | Checked the step order against every foreign key into the deleted tables (schema built from the migrations in memory). Retry links are cleared before the placement goes. |
| Live workload re-checked inside each batch; refused with nothing deleted | YES | See finding 4 on the form of the check. |
| Interrupted deletion resumable, progress kept | YES | Only a new request resumes it. |
| Repeated or concurrent delete does not redo the work | YES | The claim is per process; two processes would share the work safely. |
| A pool left `deleting` by the old code is not resumed by a deploy | YES | Reconciler loads no `deleting` pool; nothing sweeps them. |
| Nothing starts new work for a pool in `deleting` | **NO** | Finding 1. Admission, pool actions, webhooks, OAuth and the reconciler's state writes are guarded. |
| Child lookups indexed, proven by `EXPLAIN QUERY PLAN` over schema-derived foreign keys | YES | New `host_commands` index rather than a replacement, with the reason given. |
| Index build during the upgrade documented, guaranteed versus likely | YES | `docs/disaster-recovery.md`, "Upgrade a large database"; rollback included, not tried with an older binary. |
| Sibling deletes checked; small ones fixed; others listed | YES | Agent log prune fixed; the list in `handoff-F.md` still has to be posted on #402. |
| Required tests 1 to 7, on real WAL files | YES | Present and on the real path. |

## Quality audit

| Area | Result | Notes |
|------|--------|-------|
| API consistency | PASS | `200`, `202`, `409` match `docs/fleet-api.md` and the OpenAPI file, except finding 2. |
| Error handling | PASS | A failure after a `202` is logged only, which the docs say. |
| UI/UX match to spec | PASS | A `202` is announced as "being deleted"; `pool_deleting` has text. No test. |
| Accessibility | N/A | No markup change. |
| Architecture gate | PASS | Drift: none found. Duplication: finding 4 only (warn). The handler's move to `resources/pool_deletion.rs` follows the neighbouring submodules. |
| Code organization | PASS | `pool_has_live_workloads` now has only test callers. |
| Security | PASS | Access and admin checks precede the claim; SQL is built from constants. |
| Performance | PASS | Batches are bounded; the live-workload check starts from unfinished placements and held allocations. |
| Visual regression | N/A | `uiSurface: false`. |
| Naming consistency | PASS | |
| Test quality (`testing/test-quality.md` §7) | PASS | 17 new tests, each pinning one behaviour; cost measured by rows and steps. Nothing to delete or merge. Gap: no test for a runner start by a stale pass (finding 1). |

## Visual diff results (visual / web projects only)

Not applicable: the brief sets `uiSurface: false`, and the web edits are a toast text, a queue-reason label and types.

## Scope check

No over-delivery. The `src/` edits and the move of the handler are needed by the `202` answer. Under-delivery: finding 1.

## Rework (REWORK only)
Rework kind: production
Files:
- crates/gridops-reconciler/src/main.rs
- crates/gridops-reconciler/src/fleet.rs

## Advisory notes

- A second request that arrives while the first is about to answer `409` is told `202` "deleting", though nothing
  will be deleted (`resources/pool_deletion.rs:69`).
- The `409` row in `docs/fleet-api.md` says nothing was deleted. A `409` raised after the deletion began (from the
  runner manager, or a workload found between batches) would not fit that.
- `evidence.md` says the reconciler never starts work for a `deleting` pool because it never loads one. That holds
  only for passes that begin after the mark.
- The pull request body still needs `Closes #402`, the lock time of the upgrade and the rollback, and the sibling
  deletes still need their comment on #402.
- One probe command of this review, which would have removed its own temporary directory, was refused by the
  session's safety check and did not run. The check was redone in memory, so no file was left behind.
