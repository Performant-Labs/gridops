# Handoff-R: Phase 7 - Delete a runner pool in short batches and index the lookups its deletion makes  (combined review)

**Date:** 2026-12-22 (second round, after F's rework)
**Branch:** issue-402-pool-delete-lock
**Issue:** #402
**Diff base:** 872975e3668911fe442d4bf52941f63bb9e7f6f6   **Diff head:** dc305641280015abf0fee595b62373c835a4abac
**Reuse map:** `docs/handoffs/0402-pool-delete-lock/brief.md` ("Code to read": extend `delete_pool`, follow the batching pattern of `retention.rs`)
**Handoff-T reviewed:** `docs/handoffs/0402-pool-delete-lock/handoff-T-green.md`
**Handoff-F reviewed:** `docs/handoffs/0402-pool-delete-lock/handoff-F.md`
**Operator-facing report:** none (`uiSurface: false`)
**Verdict:** PASS

## Summary

PASS. F extended the existing objects and built no parallel path: `delete_pool` is batched in place with
`retention`'s batch size and pause, and the agent log prune goes through `delete_in_batches`. The first round's
blocking finding is fixed: every runner insert a stale pass or request can reach now checks, in the statement itself,
that the pool exists and is not `deleting`, and releases the capacity lease when no row goes in. Its three warnings are
addressed too. Four warnings remain, none of which misses an acceptance criterion.

## T precondition

Confirmed: `handoff-T-green.md` reports no blocking issues. No build or test was run in this review; T's results are
taken as reported. The findings below come from reading the code.

## Findings

| # | Tag | Severity | File:line | Finding | Required change |
|---|---|---|---|---|---|
| 1 | spec | warn | `crates/gridops-core/src/fleet/admission.rs:421` | The queue reason `pool_deleting` cannot occur in practice: marking a pool sets `paused=1` together with `state='deleting'`, and the `paused` branch is tested first. A queued runner of a pool left `deleting` reads "The pool is paused.", and the new web label never shows. No placement is made either way. The admission test sets only the state, and asserts the count, not the reason. | Follow-up: test for `deleting` before `paused`, and have the admission test set both and assert the reason. |
| 2 | spec | warn | `crates/gridops-api/src/resources/pool_deletion.rs:106` | A runner start already under way when the pool is marked is not stopped: the deletion removes its row (no container id yet) and the start can leave a container and its CI registration behind. It is not work begun after the mark, and a single runner's deletion has the same gap (F's "Known issues"; read from the code, not reproduced). | Follow-up: its own issue, or a line in the pull request body. |
| 3 | spec | warn | `crates/gridops-api/src/resources/pool_deletion.rs:92` | The `409` text says "Scale it to zero", which is refused for a pool in `deleting`. A pool an older version left `deleting` with a live workload gets exactly that advice. `docs/fleet-api.md:439` also says nothing was deleted, which would not hold for a `409` raised after the deletion began. | Follow-up: for a pool already `deleting`, say to wait for the workload to end; narrow the docs row. |
| 4 | drift | warn | `crates/gridops-core/src/fleet/targets.rs:996` | `pool_has_live_workloads` lost its only production caller; only tests call it now. | Follow-up: note on it that it is there for tests, or remove it and have the tests go through `mark_pool_deleting`. |

## Spec compliance

| Requirement | Compliant | Notes |
|---|---|---|
| Small batches, each its own short transaction, pool `deleting` until the last | YES | At most 500 rows per transaction, ends early after 100 ms, pause at least as long as the hold. |
| Children before parents; cascades included; pool row last | YES | Every batch starts from the first step, so a child written between two batches is removed before its parent. |
| Live workload re-checked inside each batch; refused with nothing deleted | YES | The check covers unfinished placements and held allocations; a test walks every placement state. |
| Interrupted deletion resumable, progress kept | YES | Only a new request resumes it. |
| Repeated or concurrent delete does not redo the work | YES | The claim is per process; two processes would share the work safely. |
| A pool left `deleting` by the old code is not resumed by a deploy | YES | The reconciler loads no `deleting` pool; nothing sweeps them. |
| Nothing starts new work for a pool in `deleting` | YES | Admission, the three runner inserts, the start retry, runner and pool actions, edits, both fleet saves, webhooks, OAuth and the reconciler's state writes are guarded. See finding 2 for a start begun before the mark. |
| Child lookups indexed, proven by `EXPLAIN QUERY PLAN` over schema-derived foreign keys | YES | New `host_commands` index rather than a replacement, with the reason given. |
| Index build during the upgrade documented, guaranteed versus likely | YES | `docs/disaster-recovery.md`, "Upgrade a large database"; rollback included, not tried with an older binary. |
| Sibling deletes checked; small ones fixed; others listed | YES | Agent log prune fixed; the list is posted as a comment on #402, with user deletion as #408. |
| Required tests 1 to 7, on real WAL files | YES | Present and on the real path. |

## Quality audit

| Area | Result | Notes |
|------|--------|-------|
| API consistency | PASS | `200`, `202`, `409` match `docs/fleet-api.md` and the OpenAPI file, except finding 3. |
| Error handling | PASS | A refused insert releases the lease. A failure after a `202` is logged only, which the docs say. |
| UI/UX match to spec | PASS | A `202` is announced as "being deleted". No web test. See finding 1. |
| Accessibility | N/A | No markup change. |
| Architecture gate | PASS | Drift: finding 4 only (warn). Duplication: none. The handler's move to `resources/pool_deletion.rs` follows the neighbouring submodules. |
| Code organization | PASS | Finding 4. |
| Security | PASS | Access and admin checks precede the claim; SQL is built from constants. |
| Performance | PASS | Batches are bounded; the live-workload check starts from unfinished placements and held allocations. |
| Visual regression | N/A | `uiSurface: false`. |
| Naming consistency | PASS | |
| Test quality (`testing/test-quality.md` §7) | PASS | 21 new tests, each pinning one behaviour; cost is measured by rows and steps. Nothing to delete or merge. |

## Visual diff results (visual / web projects only)

Not applicable: the brief sets `uiSurface: false`, and the web edits are a toast text, a queue-reason label and types.

## Scope check

No over-delivery and no under-delivery. The `src/` edits and the move of the handler are needed by the `202` answer.

## Advisory notes

- **`origin/master` has moved** (#403, #407). A trial merge of the diff head conflicts in `CHANGELOG.md` only; it has
  to be resolved before the pull request can merge. Migrations `0063` to `0067` are still free there and in the open
  pull request. The merged tree was not built or tested here.
- A second request that arrives while the first is about to answer `409` is told `202` "deleting", though nothing
  will be deleted (`crates/gridops-api/src/resources/pool_deletion.rs:68`).
- A refused fleet save of a pool in `deleting` shows the general `revision_conflict` text in the web form.
- The pull request body still needs `Closes #402`, the lock time of the upgrade and the rollback.
