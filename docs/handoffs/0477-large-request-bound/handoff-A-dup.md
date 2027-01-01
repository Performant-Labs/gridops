# Handoff-A-dup: Phase 7 - a job that needs the room of several runners is placed within a bound (#477)  (anti-duplication gate)

**Date:** 2027-01-01
**Branch:** issue-0477-large-request-bound
**Diff base:** 8b090b3158   **Diff head:** f94f1278ed
**Reuse map:** none as a file; "The change, by file" in `docs/handoffs/0477-large-request-bound/brief.md`
**Verdict:** PASS

## Summary

This round follows the fix round for change #510: master was merged in and one test count was corrected. F extended the object the brief
named and built no parallel path. The rule is called from `run_slice` and `evaluate`, beside #461, and every placement still goes through
`evaluate`. The child module and the table are the ones the brief asked for, and the shortfall shares `requested`, `budget` and
`allocated` with `domains_fit`. Four warnings, carried from the first round, none blocking.

What changed since the first round:

- The production code of #477 is unchanged. The diff against the new base holds only this story's changes, so the merge undid nothing
  of master.
- The only conflict was in `CHANGELOG.md`, and both sides' entries stay.
- The one code edit is in the migration test of `crates/gridops-core/src/db.rs`: the table count and one `table_exists` line, placed
  beside the neighbouring ones.
- The three commits master gained since the first base add no migration and no change under `crates/gridops-core/src/fleet`, and a
  search of their code changes found no second reader of queue reasons, allocations or workload intents.

## Findings

| # | Severity | File:line | Finding | Suggested fix |
|---|---|---|---|---|
| 1 | warn | `crates/gridops-core/src/fleet/admission_hold.rs:236` | `RoomWaits::turn` repeats two small shapes: the walk "one try per `Asks`" of `serve_lower_ranks`, and the probe-then-write step of `run_slice`. It reuses `QUEUED_SCAN`, `asks`, `probe` and `admit`, and differs in its filter and in who owns the transaction. Not a parallel admission path. | None now. If a third walk of this kind appears, share a helper. |
| 2 | warn | `crates/gridops-core/src/fleet/admission_hold.rs:51` | `ROOM_WAITS` (`asked_for`) states again which requests are waiting (queued, unplaced, runner not gone), as `QUEUED_SCAN` does. Only `runner_is_gone!` is shared. A change to what the scan leaves out must be made here too. | Optional: share the predicate as a macro, as `runner_is_gone!` is. |
| 3 | warn | `crates/gridops-core/src/fleet/admission.rs:451` | A `#[cfg(test)]` `serve_ahead` keeps the old name of `serve_lower_ranks` for one test call (`admission_shared_tests.rs:252`). It is a test-only copy of an entry point in a production module. `admit_operation` is test-only too, which the brief allows (it asked to keep the signature). | T may call `serve_lower_ranks` there and drop `serve_ahead`. |
| 4 | warn | `crates/gridops-core/src/fleet/admission_hold.rs:32` | The one hour is stated twice, here and in `turn_after_millis!`, tied only by a comment. The brief asked for the literal-macro form of the neighbouring constant; F used a plain constant and said why. | None needed. |

## Patterns referenced

- `crates/gridops-core/src/fleet/admission.rs`: `QUEUED_SCAN`, `run_slice`, `serve_lower_ranks`, `probe`, `evaluate`, `domains_fit`
- `crates/gridops-core/src/db.rs`: the table list of the migration test
- `docs/handoffs/0477-large-request-bound/handoff-A.md`, `handoff-F.md`, `handoff-S.md`
