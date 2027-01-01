# Handoff-A-dup: Phase 7 - a job that needs the room of several runners is placed within a bound (#477)  (anti-duplication gate)

**Date:** 2027-01-01
**Branch:** issue-0477-large-request-bound
**Diff base:** 6c1c2f78c1   **Diff head:** 2878f29944
**Reuse map:** none as a file; "The change, by file" in `docs/handoffs/0477-large-request-bound/brief.md`
**Verdict:** PASS

## Summary

F extended the object the brief named and built no parallel path. The rule is called from `run_slice` and `evaluate`, beside #461, and
every placement still goes through `evaluate`. The new child module and the new table are the ones the brief asked for. The resource sums
were moved out of `domains_fit` into `requested`, `budget` and `allocated`, and the shortfall uses the same three, so there is no second
copy. Four warnings, none blocking.

Checked against the plan review's warnings: only a machine that passed `candidate_compatible` and `pool_has_capacity` can be held (W-13);
only `ci_runner` requests start, end and decide a wait (W-15). The upkeep of the table does not wait for the write lock (W-16), by a
deferred transaction that treats a busy database as "skip", which is how `probe` already treats it. The new reason is listed in the three
places the brief names; the only code that reads particular queue reasons (`warm_runner.rs`) keeps its behaviour, as rule 10a says.

## Findings

| # | Severity | File:line | Finding | Suggested fix |
|---|---|---|---|---|
| 1 | warn | `crates/gridops-core/src/fleet/admission_hold.rs:236` | `RoomWaits::turn` repeats two small shapes: the walk "one try per `Asks`" of `serve_lower_ranks`, and the probe-then-write step of `run_slice`. It reuses `QUEUED_SCAN`, `asks`, `probe` and `admit`, and differs in its filter and in who owns the transaction. Not a parallel admission path. | None now. If a third walk of this kind appears, share a helper. |
| 2 | warn | `crates/gridops-core/src/fleet/admission_hold.rs:51` | `ROOM_WAITS` (`asked_for`) states again which requests are waiting (queued, unplaced, runner not gone), as `QUEUED_SCAN` does. Only `runner_is_gone!` is shared. A change to what the scan leaves out must be made here too. | Optional: share the predicate as a macro, as `runner_is_gone!` is. |
| 3 | warn | `crates/gridops-core/src/fleet/admission.rs:451` | `serve_ahead` became `serve_lower_ranks`, and a `#[cfg(test)]` function keeps the old name for one test call (`admission_shared_tests.rs`). It is a test-only copy of an entry point in a production module. `admit_operation` is now test-only too, which the brief allows (it asked to keep the signature). | T may call `serve_lower_ranks` there and drop `serve_ahead`. |
| 4 | warn | `crates/gridops-core/src/fleet/admission_hold.rs:32` | The one hour is stated twice, here and in `turn_after_millis!`, tied only by a comment. The brief asked for the literal-macro form used by the neighbouring constant; F used a plain constant and said why. | None needed. |

## For O, before the first push (not a duplication finding)

- One line of the "Limits" section of `docs/handoffs/0477-large-request-bound/brief.md` names a build machine, and that section names
  paths under a home directory. The repository is public and the brief itself asks for neutral words. T-green reported this. The branch
  was not on the remote at this review, and the earlier commits of the branch hold the line as well, so the history needs handling too.
- Master has moved two commits past the base. A trial merge had no conflict, and neither commit adds a migration.

## Patterns referenced

- `crates/gridops-core/src/fleet/admission.rs`: `QUEUED_SCAN`, `run_slice`, `serve_lower_ranks`, `probe`, `evaluate`, `domains_fit`
- `crates/gridops-core/src/fleet/warm_runner.rs`: the readers of the queue reason
- `docs/handoffs/0477-large-request-bound/handoff-A.md`, `handoff-F.md`, `handoff-T-green.md`
