# Handoff-A-dup: Phase 7 - Start commands starve behind slow prepares  (anti-duplication gate)

**Date:** 2026-12-11
**Branch:** fix/318-start-starvation
**Diff base:** eede8ba254c1526dc3d04a25128bc5e208934574   **Diff head:** 630f06db18be03cfdf731c4fe51e1c61f3ed9ee4
**Reuse map:** none (no `survey.md`); the brief's "Notes for the implementor" and handoff-A.md findings 2 to 7 served as the map
**Verdict:** PASS

## Summary

PASS. F extended every object A named and built no parallel path. Each item went into the existing object:

- Item 1: `NEXT_DELIVERY` is changed in place (`ORDER BY c.deadline_at,c.cursor`), with its plan test kept green.
- Item 6: the undelivered record is written from `cancel_undeliverable` through `audit_and_event`, as `settle_unreceived` writes `fleet.command.unreceived`. The concern sits beside `start-failures` in `collect_live` and is read on the same index as `start_failures_since`.
- Item 3: the cap is a per-candidate refusal beside `domains_fit` in `admit_operation`, with its reason code and a named default const. It is configured through the existing `set_host_budget` / `BudgetChange` / `BudgetBody` seam, with a new nullable column. It adds no second eligibility definition in `targets.rs` or `autoscaling.rs`.
- Item 2: the start is a reconciler worker (`start_worker`) in the pattern of `github_sync_worker` and `gitlab_poll::worker`. It runs `start_prepared`, which is the old `tick` loop body moved, not copied. `tick` calls that same function, so the step has one body and one owner.
- Item 4: the pull check stays in `DockerRuntime::prepare` and goes through the module's one Docker CLI seam. `docker()` is now a thin wrapper over `docker_within(limit, args)`. No second `Command`-spawning helper and no HTTP registry client was added.

## Findings

| # | Severity | File:line | Finding | Suggested fix |
|---|---|---|---|---|
| 1 | warn | `crates/gridops-reconciler/src/fleet.rs:68-95` | `StartClaim` and the static `STARTING` set are a new claim primitive beside `tart_lane::TartClaim`. It is not a duplicate: `TartClaim` is a single-lane, per-`Arc` boolean, and `StartClaim` is keyed by placement id. No keyed claim exists in the reconciler to reuse, and A finding 3 asked for "one in-process claim, as `tart_lane` claims its start". F's reason for a process-wide static (six test modules build `Reconciler` by struct literal) is recorded in handoff-F. A follow-up could move it onto `Reconciler` once those literals are consolidated. | None required. O may open follow-up work. |
| 2 | warn | `crates/gridops-api/src/fleet/health_live.rs` (`command_noun`, `undelivered_since`) | A new `undelivered_since` read sits beside `start_failures_since`. It is a different event kind (`fleet.command.undelivered` against `placement_failed`) and the two are not interchangeable, so folding them would be wrong. The concern's per-kind aggregation is local. | None. |
| 3 | warn | `src/features/fleet/machine-budget-section.tsx` (`PendingPreparesForm`) | A separate small form instead of a fourth field in `BudgetForm`. F justified it: `tests/machine-budget.test.ts` pins `budgetDraft(...)` to `{cores, memoryGb, diskGb}`. It reuses the same `PUT /fleet/hosts/{id}/budget` seam and `budgetRequestSchema`, so there is no parallel API path. | None. |

No `block` finding. The brief called for extending, and F extended. The new objects (`StartClaim`, `busy_preparing`, `PendingPreparesForm`, `start_worker`, `ensure_image` and its helpers) each have a stated reason in handoff-F and in A's rulings, and none restates an existing object.

Architectural drift check on the diff:

- **Layering:** correct. Core registry reads `admission::DEFAULT_MAX_PENDING_PREPARES` (a sibling module in `fleet`). The API and reconciler depend on core, never the reverse. Provider registration stays in the reconciler.
- **Cross-cutting:** consistent. Events go through `audit_and_event`, logs use `tracing::warn!` (core already depends on `tracing`), and no metrics facility or counter column was added.
- **Placement:** the migration `0055_host_max_pending_prepares.sql` follows the numbering. The new test files are named for the story and sit beside their neighbours.
- **Shared seams for #316:** touched as flagged in handoff-A.md finding 1. F recorded in handoff-F that whichever PR lands second must reconcile them.

## Notes for F

None required (PASS).
