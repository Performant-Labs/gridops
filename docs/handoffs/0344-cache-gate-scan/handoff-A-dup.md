# Handoff-A-dup: Phase 7 - #344 (a) cache-gate scan  (anti-duplication gate)

**Date:** 2026-12-12
**Branch:** feat/344-cache-gate-scan
**Diff base:** 0d1267f   **Diff head:** e26ae40
**Reuse map:** handoff-A.md (Reuse baseline; no survey.md) and the brief's amendment section
**Verdict:** PASS

## Summary
F extended the objects the amended brief named and built no parallel path. The credential resolution was extracted into `app_credentials`, which `installation_token` and the scan now share. `GitHubClient` gained status-aware methods beside `try_post_empty` / `try_delete`. The concern mapping reuses `Concern` / `ConcernSubject::Fleet` / `Severity` and enters through `collect_live`. The docs extend the existing `docs/fleet-agent.md` section. The new objects (core `cache_gate`, reconciler `cache_gate_scan`, migration 0060) are the ones the brief called for.

## Findings
| # | Severity | File:line | Finding | Suggested fix |
|---|---|---|---|---|
| 1 | warn | `crates/gridops-reconciler/src/agent.rs:526` | A third, pre-existing copy of App credential resolution (`repository_token`) is left in place. A's earlier note said "may", and its error text differs. Not drift from this diff. | Optional follow-up: have `repository_token` use `app_credentials`. |
| 2 | warn | `crates/gridops-reconciler/src/cache_gate_scan.rs:574` | A hand-rolled `encode` percent-encoder. I found no existing helper in the repo, so it is not a duplicate. The workspace already has `url`, whose percent-encoding could replace it. | Optional: use `url`'s percent-encoding instead of a local encoder. |
| 3 | warn | `crates/gridops-reconciler/src/cache_gate_scan.rs:~200` | `recent_repositories` repeats the sync's repository filter (`archived=0`, installation not suspended) as inline SQL. The brief asked for the sync's filter on top of the runner-to-placement join, so this is deliberate. If there is a shared filter constant later, fold it in. | None needed now. |

No duplication; the extension is clean. The `GitHubAnswer` / `try_get` / `try_scoped_installation_token` additions in core `github.rs` keep `scoped_installation_token`'s answer and error text (it now delegates). The pure mapping is in core and the API reads the tables in one bounded read, as the brief's snapshot/rollup pattern said. Shared-code edits (`installation_token`, `scoped_installation_token`, `collect_live`) are the planned refactor-to-extend, not drive-bys.

## Notes for F
None; no block findings.
