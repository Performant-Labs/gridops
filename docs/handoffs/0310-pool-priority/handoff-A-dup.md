# Handoff-A-dup: Phase 7 - Choose-first and choose-last pools  (anti-duplication gate)

**Date:** 2026-12-10
**Branch:** feat/310-pool-priority
**Diff base:** 4b0dd31   **Diff head:** f7fe22f
**Reuse map:** none (no survey.md); the brief's "Known sites" and handoff-A.md findings 1-8 served as the map
**Verdict:** PASS

## Summary
F extended the existing objects and built no parallel path. The tier is one exported macro, `pool_choice_tier!` (beside `pool_room!` in `autoscaling.rs`, as handoff-A finding 1 ruled). It is the first `ORDER BY` key at all four pool-choice queries: the webhook scaler, `github_job_candidates`, `gitlab_job_candidates` and the reconciler's `load_pools`. Validation is one `validate_pool_choice` helper, shared by `CreateRunnerPool::validate` and the PUT handler, which checks the merged values. The fields ride the existing `run_untagged` path (`Option<bool>` on update, `#[serde(default)]` on create, `PoolAccess`, the detail JSON, the list SELECT and the audits). `maybe_scale_down` was changed in place with a `choose_last` branch, with no new drain pass and no second label matcher. On the web side, `Switch` + `SettingsRow` and one shared `validateChoice` in `schemas.ts` match the existing form pattern. Docs are one new section in `docs/fleet-api.md`, with no new doc file.

## Findings
| # | Severity | File:line | Finding | Suggested fix |
|---|---|---|---|---|
| 1 | warn | `crates/gridops-reconciler/src/main.rs` (`Pool.choose_first`) | The field is read by no Rust path and carries `#[allow(dead_code, reason = ...)]`. Ordering happens in SQL via the macro, so the allow is deliberate and justified in writing. It works against the workspace's lint-strict stance, so it is a minor smell. | Optional: drop the field from `Pool` and `pool_query!` (the macro orders by the column without selecting it), or keep it as is. Not a duplication issue. |
| 2 | warn | `src/features/runner-pools/schemas.ts` (`poolChoicePayload`) | A new helper sends the pair only when a switch differs from the stored value. It is one shared helper used by both forms, not duplicated logic, but it is slightly more machinery than the neighbouring fields (`autoscalingEnabled`, `runUntagged`). | None required; a keep-what-you-were-not-told contract justifies it. |

No other file creates a second path. Webhook control flow is unchanged (handoff-A finding 2). Fleet admission, `health_live.rs` and the other grep hits were left alone as "not pool choice" (finding 7). No duplicate pool-order logic exists in Rust, and no second ownership or label matcher was introduced (finding 3).

## Notes for F
None required (PASS). If the PR lists the sites changed and the sites judged not pool choice, as the brief asks, use handoff-A finding 7 for the second list.
