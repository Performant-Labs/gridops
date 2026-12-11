# Handoff-A-dup: Phase 7 - Clean an uncertain placement whose start was never confirmed, by placement  (anti-duplication gate)

**Date:** 2026-12-11
**Branch:** fix/331-cleanup-by-placement
**Diff base:** 467e5f6   **Diff head:** 3eabf37
**Reuse map:** none (no `survey.md`); the brief and `handoff-A.md` rulings 1 to 4 serve as the map
**Verdict:** PASS

## Summary
F extended the analogous objects and built no parallel path. All four of A's up-front rulings hold. There is one database kind (`"cleanup"`), the settlement path is unchanged, the capability gate is inside `issue_command`'s transaction, and the runtime lookup is the one behind `interrupted_start`. Two small `warn` items are recorded below.

## Ruling check
- **Ruling 1 (one database kind):** `AgentOperation::CleanupPlacement` is a field-less variant. `database_kind()` returns `"cleanup"` for it, beside `Cleanup { expected_resource }`, which is unchanged. No new CHECK-constrained kind, and `apply_to_placement`'s `"cleanup"` arm is the only settlement path. The stale-epoch exemption in `issue_command` includes the new variant.
- **Ruling 2 (no fabricated identity):** `Cleaned.local_identity` and both claims' `resource` became `Option` with `skip_serializing_if`, so existing `Cleaned` answers are byte-identical. `evidence_matches` keeps `Cleanup` requiring `Some(expected)`. The `CleanupPlacement` arm requires the three to agree.
- **Ruling 3 (gate in the transaction):** `issue_command` reads `h.cleans_by_placement` in its own SELECT and refuses with `CleanupByPlacementUnsupported`. `finish` pre-checks through `host_cleans_by_placement` so an older agent sees nothing logged or counted. The handshake field copies `results_flushed`, and migration 0057 plus the new-session UPDATE write it each session.
- **Ruling 4 (one lookup per runtime):** `Dispatcher::cleanup_by_placement` reuses `RuntimeHelper::interrupted_start` and `bind_local_identity`, and hands the helper an ordinary `Cleanup { expected_resource }`. The docker retry parameters branch inside the existing `interrupted_start` loop. There is no second trait method and no copied inspect logic. `finish` extends the existing `issue_command` call and keeps the confirmed-start path as it was.

## Findings
| # | Severity | File:line | Finding | Suggested fix |
|---|---|---|---|---|
| 1 | warn | `crates/gridops-host-agent/src/journal.rs:~288` | `rebooted_since_start` is a sibling of `rebooted_since`: the same boot comparison, keyed by the environment's newest `start_runner` instead of by command id. The key is genuinely different (a cleanup has no start command id), so this is not a parallel path, but the boot-compare tail is repeated. | Optional follow-up: share the final `boot != probe::boot_id()` comparison. Not blocking. |
| 2 | warn | `crates/gridops-host-agent/src/docker.rs:~1330` | `interrupted_start` picks its retry budget by `matches!(request.operation, CleanupPlacement)`, so one method serves two callers by inspecting the operation. It is a single loop with a parameter, which is what ruling 4 allowed, and it keeps the lookup in one place. | None needed. Revisit if a third caller appears. |

No architectural drift found in the rework. Layering holds (route, handler, service, journal), the dependency direction is unchanged, and naming matches neighbours (`cleans_by_placement`, `CleanupPlacement`, `host_cleans_by_placement`).

## Notes for F
None; PASS.
