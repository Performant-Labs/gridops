# Handoff-A-dup: Phase 7 - #344 (a) cache-gate scan  (anti-duplication gate)

**Date:** 2026-12-12
**Branch:** feat/344-cache-gate-scan
**Diff base:** 95dd298 (my last PASS)   **Diff head:** 26e42d1 (the whole feature diff since the plan review is 0d1267f..26e42d1)
**Reuse map:** handoff-A.md (Reuse baseline; no survey.md) and the brief's amendment section
**Verdict:** PASS

## Summary
This cycle's diff since my last PASS (95dd298..26e42d1) is test-only. It adds three tests (`crates/gridops-core/tests/cache_gate.rs` and `crates/gridops-reconciler/src/cache_gate_scan_tests.rs`) and changes no production file. The earlier verdict therefore stands. F extended the objects the amended brief named and built no parallel path:
- `app_credentials` is shared by `installation_token` and the scan.
- `GitHubClient` gained status-aware `try_get` and `try_scoped_installation_token` beside `try_post_empty` / `try_delete`.
- The concern mapping uses `Concern` / `ConcernSubject::Fleet` / `Severity` and enters through `collect_live`.
- The docs extend `docs/fleet-agent.md`.

The new objects (core `cache_gate`, reconciler `cache_gate_scan`, migration 0060) are the ones the brief called for.

## Findings
| # | Severity | File:line | Finding | Suggested fix |
|---|---|---|---|---|
| 1 | warn | `crates/gridops-reconciler/src/agent.rs:526` | A pre-existing third copy of App credential resolution (`repository_token`) stays in place. Its error text differs, and it is not drift from this diff. | Optional follow-up: have `repository_token` use `app_credentials`. |
| 2 | warn | `crates/gridops-reconciler/src/cache_gate_scan.rs` (`encode`) | A local percent-encoder. I found no existing repo helper, so it is not a duplicate. The workspace already has `url`. | Optional: use `url`'s percent-encoding. |
| 3 | warn | `crates/gridops-reconciler/src/cache_gate_scan.rs` (`recent_repositories`) | It repeats the sync's repository filter (`archived=0`, installation not suspended) as inline SQL. The brief asked for that filter on top of the runner-to-placement join, so this is deliberate. | None now. Fold it into a shared filter if one appears. |

Rework-cycle check: the three new tests reuse the existing helpers (`case_files`, `found`, `Harness`, `fixture`, `keys`, `DAY`). The only new helper is `padded_to`, which has no analogue. No duplicated fixture or harness, and no drift introduced.

No duplication; the extension is clean.

## Notes for F
None; no block findings.
