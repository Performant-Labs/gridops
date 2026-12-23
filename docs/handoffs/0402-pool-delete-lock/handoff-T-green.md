# Handoff-T-green: Phase 7 - Delete a runner pool in short batches and index the lookups its deletion makes

**Date:** 2026-12-22
**Branch:** issue-402-pool-delete-lock
**Issue:** #402
**Handoff-F reviewed:** `docs/handoffs/0402-pool-delete-lock/handoff-F.md`
**Handoff-T-red:** `docs/handoffs/0402-pool-delete-lock/handoff-T-red.md`

**Verdict: PASS.** The whole workspace and the web suites are green. No production code has to change.

## Test changes made in this phase

No production code was changed.

Repairs, both flagged by F:

- `crates/gridops-core/tests/fleet_schema.rs` (`gitlab_tables_enforce_the_pinned_constraints`): added
  `gitlab_jobs_pool_idx` to the pinned index list. The brief requires the index, so the old list was wrong.
- `crates/gridops-core/src/fleet/registry/query_plan_tests.rs`: the comment no longer says `fleet_events` has no
  index on `placement_id`. The assertions are unchanged.

New or changed tests, for behaviour F added or documented that nothing covered:

| Test | Pins |
|---|---|
| `fleet_http/pool_delete.rs`: `a_pool_with_a_live_workload_is_refused_and_can_be_deleted_once_it_ends` (new) | `409` with no row changed and the pool not marked; after the workload ends, `200 {ok}`. So a refusal does not leave the in-memory claim held. |
| same file: `a_webhook_about_a_pool_being_deleted_leaves_it_deleting` (new) | Installation suspended or deleted, and repository removed, leave the pool `deleting` and paused. |
| same file: `a_deletion_goes_on_when_its_client_goes_away` (replaces `a_delete_whose_client_goes_away_can_be_asked_for_again`) | The documented contract: a request made meanwhile gets `202 {ok, deleting}`, and the pool goes without another request. |
| same file: `a_pool_being_deleted_cannot_be_put_back_to_work` (extended) | `PUT` answers `409` too. |
| `crates/gridops-reconciler/src/main.rs` test module: `a_pass_that_loaded_a_pool_before_its_deletion_leaves_it_deleting` (new) | Four state writes of a pass that loaded the pool before the delete request leave it `deleting`. |

## GREEN confirmation

All under the run's build environment and process guard, with the machine state GREEN at the start of each step.
The workspace did not fit in one 10-minute command, so the crates were run in groups.

| Crate | Result |
|---|---|
| `gridops-agent` | 41 passed |
| `gridops-api` | unit 209, `control_plane_contracts` 42, `fleet_http` 193 passed |
| `gridops-core` | lib 455, `pool_delete` 8, `fleet_schema` 17, `retention` 10, every other test binary passed |
| `gridops-reconciler` | 197 passed |
| `gridops-host-agent`, `gridops-tart-agent` | passed |
| `gridops-manager` | 117 passed with a short `TMPDIR` |

`gridops-manager` first failed 14 tests with `path must be shorter than SUN_LEN`: the run's `TMPDIR` is too long for
the Unix sockets those tests create. The crate is unchanged, and all 117 pass with a short temporary directory.

Ignored tests are the ones already marked ignored in the workspace.

**The tests fail without the behaviour.** Phase 4 showed the 13 original tests RED. For the new ones, guards were
removed temporarily (the edit's `refuse_while_deleting`, the suspended-installation guard, the claim's release, two
reconciler guards) and the four tests run: all four failed, on the edit answering `200`, the pool ending `draining`,
the second delete answering `202`, and the pool ending `active` and `backoff`. The files were restored, and the
working-tree diff was identical before and after.

## Tier 1 results

| Check | Result |
|---|---|
| `cargo fmt --all -- --check` | PASS (after formatting the new test) |
| `cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` | PASS |
| `cargo test`, by crate, as above | PASS |
| `npm run build` (with `tsc`), `npm run lint` | PASS |
| `npm test` | PASS, 776 tests |
| `npm run validate:openapi` | PASS, valid, 72 warnings |
| `npm run test:a11y` (Playwright, headless, recorded API answers) | PASS, 243 tests |
| `sh scripts/test-build-info.sh`, `node --test scripts/fleet-health-guard.test.mjs` | PASS |
| Server start and API smoke | PASS: `fleet_http` starts the real API binary |

F's figures match. The differences are the repaired schema test, two more HTTP tests and one more reconciler test.
F did not report `gridops-agent`, `gridops-host-agent`, `gridops-manager`, `gridops-tart-agent` or the Playwright run.

## Tier 2 results

| Check | Method | Result |
|---|---|---|
| Coverage | Each criterion mapped below | PASS |
| Test quality and proportion | Each new test fails alone for its reason; one reconciler test covers four writes; no duplicate tier | PASS |
| Lock time per batch | Read the plan of every batch statement and of the live-workload check (empty migrated database, host SQLite 3.46): all use an index, no temporary sort | PASS |
| Batch bound against cascades | Listed the cascades from the deleted tables: beyond the batch steps only small configuration tables, one finish-queue row and `SET NULL` on log streams | PASS |
| Live-workload check | The new state ranges are equivalent to `live_placement!`'s `NOT IN` list | PASS |
| API contract | `200`, `202`, `409` match `docs/fleet-api.md` and `docs/openapi` | PASS |
| Auth | The handler checks pool access and admin before it claims or starts anything; `token_access` tests pass | PASS |
| Type safety | `tsc` and clippy clean; no `any` added | PASS |
| Migration safety | `0063` to `0067` add indexes only, `IF NOT EXISTS`; no data touched | PASS (rollback not tried, see below) |

## Acceptance criteria status

| Criterion | Status and backing test |
|---|---|
| Short transactions, pool `deleting` until the last, writers not starved | PASS: `a_long_history_is_deleted_in_bounded_transactions_with_the_pool_row_last`, `another_connection_keeps_writing_while_a_long_history_is_deleted` |
| Interrupted deletion (client gone, API restarted) resumes and keeps progress | PASS: `an_interrupted_deletion_keeps_its_progress_and_a_new_one_finishes_it`, `a_deletion_goes_on_when_its_client_goes_away` |
| A second or concurrent delete does not redo the work | PASS: `two_delete_requests_at_once_delete_a_pool_left_deleting_once`, `two_deletions_of_one_pool_at_once_both_end_cleanly` |
| Child lookups indexed, proven by `EXPLAIN QUERY PLAN` | PASS: `every_foreign_key_check_of_a_pool_deletion_is_an_index_lookup_of_the_deleted_row`, `deleting_a_small_pool_does_not_read_its_machines_history` |
| Live workload refused, nothing deleted, before or during | PASS: `deleting_a_pool_takes_its_finished_fleet_history_with_it`, `a_workload_that_appears_during_a_deletion_stops_it`, `a_pool_with_a_live_workload_is_refused_and_can_be_deleted_once_it_ends` |
| Nothing starts work for a pool in `deleting` | PASS: admission, pool-action, webhook and reconciler tests above |
| A pool already `deleting` is not resumed by a deploy | PASS: `two_delete_requests_at_once_...` (API start), `a_pass_prunes_agent_logs_in_batches_and_deletes_no_pool` |
| Index build during upgrade documented | PASS by reading `docs/disaster-recovery.md`, "Upgrade a large database"; not testable |
| Other pools' rows untouched | PASS: core `pool_delete` tests |
| Sibling deletes checked and listed | PASS: agent log prune test; the list to post on #402 is in `handoff-F.md` |

## Blocking issues

None.

## Advisory notes

- Not tested: the `202` after 20 s; the guards in `oauth.rs` and in the queued-job and autoscale writers; the 100 ms
  early end of a batch; rollback with an older binary; the index build on a large cold database.
- The web edits have no test: the toast for a `202` and the `pool_deleting` text. `uiSurface` is false, so no walkthrough
  looks at them. The Playwright suite does not exercise a pool deletion.
- A deletion can no longer be abandoned with "resume". A pool whose runner clean-up keeps failing stays `deleting`.
- A pool that an older version left `deleting` with a live workload gets a `409` that says to scale it to zero, which
  is refused too. It has to wait for the workload to end (F's known issue, not tried).

No UI surface (`uiSurface: false`): U is N/A.
