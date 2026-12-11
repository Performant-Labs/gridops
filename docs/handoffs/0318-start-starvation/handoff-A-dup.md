# Handoff-A-dup: Phase 7 (S rework round) - Start commands starve behind slow prepares (#318)  (anti-duplication gate)

**Date:** 2026-12-11
**Branch:** fix/318-start-starvation
**Diff base:** eede8ba254c1526dc3d04a25128bc5e208934574 (story diff); this round's delta is 1ee97f0..c2be0a1cbb14aed7b077f5bb82b70b1dd0f2d996
**Diff head:** c2be0a1cbb14aed7b077f5bb82b70b1dd0f2d996
**Reuse map:** none (no `survey.md`); the brief's "Notes for the implementor" and handoff-A.md findings 2 to 7 served as the map
**Verdict:** PASS

## Summary

PASS. The first anti-duplication pass of this story (head 630f06d) found that F extended `NEXT_DELIVERY`, `cancel_undeliverable` / `audit_and_event`, `admit_operation`, `set_host_budget`, `collect_live`, the reconciler worker pattern and `docker()`, with no parallel path. That stands: the S rework round changed only `crates/gridops-reconciler/src/fleet.rs` in production, plus docs and one test file, and the rework did not undo any of it.

The rework (S required changes 1 and 2) extends the one start step instead of adding a second:

- `start_prepared` stays `start_worker`'s step and T's entry point. Its body moved into the private `start_registering(app, AfterRefusal)`, which `tick` also calls (with `RetryNow`). So the start step still has one body and one owner; the mode only decides whether a recent refusal is waited out.
- The retry wait is a keyed in-process note (`REFUSED` / `RefusedStarts`) beside `STARTING` / `StartClaim`, with a named const (`START_RETRY_INTERVAL`) and its reason in a doc comment.
- The fleet-health table row is added to the existing "Live (`collect_live`, #201)" table, not a new doc.

## Findings

| # | Severity | File:line | Finding | Suggested fix |
|---|---|---|---|---|
| 1 | warn | `crates/gridops-reconciler/src/fleet.rs:106-155` | `REFUSED` / `RefusedStarts` is a second process-wide keyed static beside `STARTING` / `StartClaim`. It is not a duplicate: the claim says "someone is working on this placement now", the note says "its last attempt failed at T"; they have different lifetimes (the claim drops with the attempt, the note outlives it until the placement leaves `registering`). It follows the pattern the first gate accepted and the same reason (six test modules build `Reconciler` by struct literal, so state cannot sit on it). The reconciler also has DB-backed retry timers (`github_runner_cleanup.next_attempt_at`, `provision_backoff_ms`), but those are for work that must survive a restart; here a restart costs one early retry and a schema change is out of proportion. | None required. If the two statics are later moved onto `Reconciler`, move them together. |
| 2 | warn | `crates/gridops-reconciler/src/fleet.rs:110, 435-486` | The note is pruned by the step's own `registering` read, so one database's step wipes another's placements in a shared process. In production there is one database; T noted the effect only in the test binary and bounded the test (`asked <= first + 5`). Not architectural drift. | None. |
| 3 | warn | `crates/gridops-reconciler/src/start_latency_tests.rs:~182` | A doc comment line runs past the file's wrapping width and reads awkwardly ("...which a step of another test in this process can disturb, so it is not asserted here): once ..."). Cosmetic, outside this gate. | Reflow on a later touch. |

No `block` finding. The brief called for extending the start step; F extended it. The new objects of this round (`START_RETRY_INTERVAL`, `RefusedStarts`, `AfterRefusal`, `start_registering`) each have a stated reason in handoff-F and none restates an existing object.

Architectural drift check on this round's delta:

- **Layering:** unchanged. The reconciler step still calls `register_and_start` and `expire_registering`; no core or API file is touched this round.
- **Dependency direction:** no new imports or crates.
- **Naming and structure:** `START_RETRY_INTERVAL` sits beside `START_WORKER_INTERVAL`; `RefusedStarts` and `AfterRefusal` follow `StartClaim`'s type-plus-impl shape and the module's doc-comment style. `start_prepared` keeps its name and signature, so no caller or test changed.
- **Cross-cutting:** the warn log and the `registering` timeout (`REGISTRATION_TIMEOUT_MILLIS`) are unchanged; `tick` keeps retrying on every pass, so #130's cap and the pass-driven tests keep their behaviour.
- **Abstraction level:** two-value enum plus a small static map is the same level as `StartClaim`; no trait, config key or table was added.
- **Docs:** the concern row is in the existing `collect_live` table in `docs/design/fleet-health.md`; the retry sentence is corrected in place in `docs/fleet-api.md`; the CHANGELOG entry is extended, not duplicated.

## Notes for F

None required (PASS).
