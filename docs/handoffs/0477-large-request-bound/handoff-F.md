# Handoff-F: Phase 5 - a job that needs the room of several runners is placed within a bound (#477)

**Date:** 2027-01-01
**Branch:** issue-0477-large-request-bound
**Issue:** #477

## Fix round for change #510 (2027-01-01, 1:02 PM MST)

The sections after this one describe the first implementation; its code is unchanged in this round.

**T has one edit to make before the push: `crates/gridops-core/src/db.rs`, see "For T" below. Until then CI stays red.**

### What was done
- Merged master (8b090b31: #505, #220, #483) with `git merge --no-ff --no-commit`. The merge is staged, for the run to commit.
- `CHANGELOG.md` was the only conflict, in "Upgrading". Both entries stay: migration `0071` (#477) first, then the Tart agent (#483).
  Against master the file differs only by the two #477 entries (Upgrading and Added); against the branch no line was lost.
- `docs/fleet-api.md` and `docs/fleet-automation.md` merged without a conflict. Master adds no migration, so `0071` keeps its number.
- `decisions.md`: restart 2 of 3 and this round are logged.

### For T
`fresh_database_applies_every_migration` in `crates/gridops-core/src/db.rs` still counts the tables from before migration `0071`:
- line 495: `assert_eq!(tables, 83);` becomes `assert_eq!(tables, 84);`
- the test lists tables by name, so add beside them, for example after the two `placement_finish_*` lines:
  `assert!(table_exists(&pool, "fleet_room_waits").await?);`, with a short `#477` comment like its neighbours.

The production code is right: the migration adds exactly one table. Then run `cargo test -p gridops-core --lib -- db::tests`.

### Findings
| Finding | Result |
|---|---|
| CI: Rust tests (part 3 of 4) | Real; a stale count in a test. Passed to T, above. |
| CI: Rust format, lint, and tests | No defect of its own: in `ci.yml` this job only sums up `rust-checks` and `rust-tests`. |
| Conflict with master | Fixed. |
| Review: sensitive path `0071_fleet_room_waits.sql` | No defect: one new table, covered by `fleet_schema` and `pool_delete`. |
| Review: destructive DDL in `CHANGELOG.md` | Not applicable: it is the text of the rollback note. |
| Review: two removed functions in `admission.rs` | Not applicable: the code moved, nothing was dropped. |
| Review: long reason at 360 px | Nothing to change; the audit's screenshots show no clipped text. |
| Review: `Refs` or `Closes` | Already addressed in the body of the change, by the answer posted there. Not checked here. |
| Merge queue box | Not a finding. |

The answers already posted to the review stay as they are.

### Tests on the merged tree
```
cargo test -p gridops-core --lib -- fleet::admission db::tests     96 passed, 1 FAILED (the count above), 2 ignored
cargo test -p gridops-core --test fleet_schema / pool_delete       18 / 10 passed
cargo test -p gridops-core --test api_tokens / fleet_contracts     11 / 4 passed
cargo test -p gridops-reconciler -- given_up per_run tart_outage start_tests    332 passed, 2 ignored
cargo test -p gridops-api -- job_timing token_access api_tokens health          107 passed, 4 ignored
npx vitest run fleet-waiting-reason fleet-api-tokens api-tokens-section         27 passed
cargo clippy (core, reconciler, api; all targets; -D warnings)     clean
cargo fmt --all -- --check                                         clean
```
Clippy ran with `-A clippy::unused_async_trait_impl`, as in the first implementation.

### Files changed in this round
`CHANGELOG.md` and the merge itself; no production code of #477.

## What was done
- `migrations/0071_fleet_room_waits.sql` (new): the table of waits, one row per platform.
- `crates/gridops-core/src/fleet/admission_hold.rs` (new, child module `hold` of `admission`): the rule. `RoomWaits` is what one slice
  knows: the waits, the held machine, the turns of the due platforms, the shortfall, and the upkeep of the table.
- `crates/gridops-core/src/fleet/admission.rs`: the call sites in `run_slice` and `evaluate`. The sums of `domains_fit` are now in
  `requested`, `budget` and `allocated`, which the shortfall uses too; its results are the same.
- `crates/gridops-reconciler/src/given_up.rs`: the two comments of rule 10a, no code.
- `src/features/fleet/fleet-profile-section.tsx`: the text of the new reason.
- Docs: a new section in `docs/fleet-api.md` and three pointers to it, the reason table in `docs/fleet-automation.md`,
  `docs/per-run-runners.md` (W-18), and `CHANGELOG.md` (Upgrading and Added).

## Design decisions
- **Writing the table without waiting for the lock (W-16).** The upkeep is one deferred transaction that reads first and then writes.
  SQLite refuses such a write at once when another writer is at work, without calling the busy handler, so the connection's 5 s timeout
  needs no change and no restoring. The lock test shows it. Skipped upkeep is done by the next slice; this one goes by what it knows.
- **One write per slice, after the turns.** Quiet rows are left out when the table is read, before anything is refreshed (B-8). Their
  deletion, the refresh of `seen_at` and `held_host_id` are then written together, and only if something changed.
- **The machine to hold (W-14)** is the one with the smallest shortfall over all distinct `Asks` of the platform, the second of the
  reviewer's two options. It needs no memory of the last choice.
- **Younger due platforms still get their turn** when an older one holds a machine; they can be placed on any other machine.
- **A request withdrawn between two reads of a slice** counts as "nobody asks", so the stored hold stays (rule 6).
- **An axis of which nothing is asked** doesn't count in the shortfall, but a machine whose persistent runners alone exceed its budget
  there is not eligible: `domains_fit` refuses it for ever.
- **The grace is 5 minutes after `seen_at`.** A pass runs every 30 s by default, and an expired request doesn't pause its pool (A
  checked that), so several passes fit in it. `seen_at` is at most a minute old, so the grace after the last request is 4 to 5 minutes.

## Reuse / extend-vs-new
Extends `run_slice` / `evaluate` beside #461, as the brief asks. The turn uses `QUEUED_SCAN`, `Asks`, `probe` and the write pass of
admission. The new file and table are the ones the brief names.

## Architecture notes for A
- `evaluate`, `probe` and the write pass (`admit`) take `&mut RoomWaits`. Nothing outside `fleet::admission` changes its interface.
- A new table with a cascade from `pool_execution_profiles`; `DELETION_STEPS` needs no entry.
- A new value of the queue reason: `machine_held_for_a_larger_request`.
- Each slice has one more read (`ROOM_WAITS`). Without statistics it finds the requests through `workload_intents_queue_idx` with all
  three columns (query plan checked). Only while a platform is due does the whole queue get read once more, as `serve_lower_ranks` does.

## Deviations from spec / wireframe
- `HOLD_AFTER_MILLIS` is a plain constant, not a macro with a constant made from it: no SQL text needs the number, it is never bound
  into a statement. Its comment says it is the same hour as `turn_after_millis!`.
- No test-only entry with a given `now`, as T asked: nothing would call it. `run_slice` reads `now` once and passes it down.
- W-16 suggested a timeout of 0 on the connection; see the first design decision.

## Tier 1 self-check (incl. tests now GREEN)
```
cargo clippy -p gridops-core -p gridops-reconciler --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl   clean
cargo fmt --all -- --check                                                clean
cargo test -p gridops-core --lib -- fleet::                               282 passed, 0 failed, 2 ignored (measurements); all 22 room_tests ok
cargo test -p gridops-core --test fleet_schema --test pool_delete         18 and 10 passed, 0 failed
cargo test -p gridops-reconciler per_run                                  267 passed, 0 failed, 1 ignored
cargo test -p gridops-reconciler given_up                                 11 passed, 0 failed
npx vitest run tests/fleet-waiting-reason.test.ts --maxWorkers=2          1 passed
npx eslint src/features/fleet/fleet-profile-section.tsx                   clean
```
Not run: `tsc` (T found it red for a generated file this worktree lacks), the API crate's tests and the full suites (CI runs them).

**The compile cache.** The shared server still fails as T described. I left it alone and ran each command with a cache server of its own on
a private port (`SCCACHE_SERVER_PORT`), same cache folder and same size cap, stopped at the end of the command.

## Evidence appendix
`docs/handoffs/0477-large-request-bound/evidence.md`

## Tests that look wrong (for T)
None is wrong. One calls a private function whose signature had to grow: `admission_shared_tests.rs:252` calls `serve_ahead` with four
arguments. The function is now `serve_lower_ranks` with the slice's `RoomWaits`, and a `#[cfg(test)]` `serve_ahead` keeps the old call
working. If T calls `serve_lower_ranks` there, that helper can go. `admit_operation` is `#[cfg(test)]` for the same reason.

## Known issues
- The limits the brief keeps (rule 10), all in the docs: room on the held machine counts as free when a pool is chosen and when idle
  runners are given up, and an idle runner there frees its room only after its next job or its idle limit.
- If the held machine can't take the request for a moment (no fresh heartbeat, say, or the pool at its maximum), it isn't held in that slice.
- No test covers the second decision inside one slice, when the platform a machine is held for is placed during the scan itself.

## Files changed
- `migrations/0071_fleet_room_waits.sql`
- `crates/gridops-core/src/fleet/admission_hold.rs`
- `crates/gridops-core/src/fleet/admission.rs`
- `crates/gridops-reconciler/src/given_up.rs`
- `src/features/fleet/fleet-profile-section.tsx`
- `docs/fleet-api.md`
- `docs/fleet-automation.md`
- `docs/per-run-runners.md`
- `CHANGELOG.md`
