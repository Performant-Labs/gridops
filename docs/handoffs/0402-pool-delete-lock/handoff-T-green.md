# Handoff-T-green: Phase 7 - Delete a runner pool in short batches and index the lookups its deletion makes

**Date:** 2026-12-22 (second round, after the combined review's REWORK)
**Branch:** issue-402-pool-delete-lock
**Issue:** #402
**Handoff-F reviewed:** `docs/handoffs/0402-pool-delete-lock/handoff-F.md`
**Handoff-T-red:** `docs/handoffs/0402-pool-delete-lock/handoff-T-red.md`

**Verdict: PASS.** The new guards are now tested and the suites are green. No production code has to change.

## Test changes made in this round

No production code was changed. F flagged no test as wrong and asked for tests of the new behaviour.

| Test | Pins |
|---|---|
| `crates/gridops-reconciler/src/start_tests.rs`: `a_pass_that_loaded_a_pool_before_its_deletion_starts_no_runner_for_it` | A pass with a stale copy of a pool records no runner and no fleet intent and asks the manager for no start, for a Docker pool, a Tart pool and a machines-only pool. Both capacity leases are given back and the Tart lane is free. |
| `crates/gridops-api/tests/fleet_http/pool_delete.rs`: `a_start_whose_pool_is_marked_for_deletion_meanwhile_records_no_runner` | The API's own start: a stand-in manager marks the pool while the admission waits. `409`, no runner row, lease released, no start. F expected this window to be hard to reach over HTTP. |
| same file: `a_pool_being_deleted_starts_none_of_its_runners` | `start`, `resume` and `restart` of a runner answer `409` "being deleted". |
| same file: `a_pool_being_deleted_refuses_new_fleet_settings` | The fleet profile and capacity `PUT`s answer `409 revision_conflict` and change neither the counts nor the platforms. |
| `crates/gridops-core/tests/pool_delete.rs`: `a_released_placement_is_live_in_every_state_but_the_finished_ones` | The live-workload check agrees with the finished-state list for every placement state in the schema (review finding 4). |

## GREEN confirmation

All under the run's build environment and process guard, with the machine state GREEN at the start of each step.

| Crate | Result |
|---|---|
| `gridops-core` | lib 455, `pool_delete` 9, `fleet_schema` 17, `retention` 10, every other test binary passed |
| `gridops-reconciler` | 198 passed |
| `gridops-api` | unit 209, `control_plane_contracts` 42, `fleet_http` 196 passed |
| `gridops-agent`, `gridops-host-agent`, `gridops-manager`, `gridops-tart-agent` | passed (`gridops-manager` 117), with a short `TMPDIR` for the manager's Unix sockets |

Ignored tests are the ones already marked ignored in the workspace.

**The tests fail without the behaviour.** Each guard was removed temporarily, in two batches: the two reconciler inserts,
the API insert, the runner-action refusal, both fleet `PUT` guards, and one state range of the live-workload check. All
five new tests failed for their own reason (runners recorded, `503` or `500` or `200` in place of `409`, a `reserved`
placement not counted). The files were restored and the working-tree diff was identical before and after.

## Tier 1 results

| Check | Result |
|---|---|
| `cargo fmt --all -- --check` | PASS |
| `cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` | PASS |
| `cargo test`, by crate, as above | PASS |
| `npm run build` (with `tsc`), `npm run lint` | PASS |
| `npm test` | PASS, 776 tests |
| `npm run validate:openapi` | PASS, valid, 72 warnings |
| `npm run test:a11y` (Playwright, headless, recorded API answers) | PASS, 243 tests (see below) |
| `sh scripts/test-build-info.sh`, `node --test scripts/fleet-health-guard.test.mjs` | PASS |
| Server start and API smoke | PASS: `fleet_http` starts the real API binary |

**Playwright was flaky under load.** The first run of this round failed 1 test and the second 4, on layout checks of
different pages, with a load average above 100. The pages of the second run's failures passed one at a time (48
tests), and the next full run with `--workers=2` passed all 243. This round changed no web file.

F's figures match: the three crates' suites, format and clippy pass. F did not re-run the web checks in this round.

## Tier 2 results

| Check | Method | Result |
|---|---|---|
| Coverage | The review's findings 1 to 4 each have a test | PASS |
| Test quality and proportion | One behaviour per test, each at the cheapest tier that reaches it; nothing duplicated | PASS |
| Every place that records a runner | Searched the crates' `INSERT INTO runners`: the two reconciler inserts and the API insert are guarded, the start retry decides under the write lock, the rest are test code | PASS |
| Error handling | A refused insert releases the lease; `FleetError::PoolDeleting` maps to `409` | PASS |
| API contract | `409` matches `docs/fleet-api.md`; the OpenAPI file lists these `PUT` errors under `default` | PASS |
| Type safety, auth, migrations | Clippy and `tsc` clean; the new refusals come after the access checks; no migration changed this round | PASS |

## Acceptance criteria status

| Criterion | Status and backing test |
|---|---|
| Short transactions, pool `deleting` until the last, writers not starved | PASS: `a_long_history_is_deleted_in_bounded_transactions_with_the_pool_row_last`, `another_connection_keeps_writing_while_a_long_history_is_deleted` |
| Interrupted deletion (client gone, API restarted) resumes and keeps progress | PASS: `an_interrupted_deletion_keeps_its_progress_and_a_new_one_finishes_it`, `a_deletion_goes_on_when_its_client_goes_away` |
| A second or concurrent delete does not redo the work | PASS: `two_delete_requests_at_once_delete_a_pool_left_deleting_once`, `two_deletions_of_one_pool_at_once_both_end_cleanly` |
| Child lookups indexed, proven by `EXPLAIN QUERY PLAN` | PASS: `every_foreign_key_check_of_a_pool_deletion_is_an_index_lookup_of_the_deleted_row`, `deleting_a_small_pool_does_not_read_its_machines_history` |
| Live workload refused, nothing deleted, before or during | PASS: `a_workload_that_appears_during_a_deletion_stops_it`, `a_pool_with_a_live_workload_is_refused_and_can_be_deleted_once_it_ends`, `a_released_placement_is_live_in_every_state_but_the_finished_ones` |
| Nothing starts work for a pool in `deleting` | PASS: the four guard tests above, plus admission, pool-action, webhook and reconciler state tests |
| A pool already `deleting` is not resumed by a deploy | PASS: `two_delete_requests_at_once_...`, `a_pass_prunes_agent_logs_in_batches_and_deletes_no_pool` |
| Index build during upgrade documented | PASS by reading `docs/disaster-recovery.md`, "Upgrade a large database"; not testable |
| Other pools' rows untouched | PASS: core `pool_delete` tests |
| Sibling deletes checked and listed | PASS: agent log prune test; the list to post on #402 is in `handoff-F.md` |

## Blocking issues

None.

## Advisory notes

- **A start already under way when the pool is marked is not stopped** (F's "Known issues", read from the code, not
  reproduced). If the runner row went in just before the mark, the deletion removes the row and the start can leave a
  running container and its CI registration behind. Deleting a single runner during its start has the same gap. It
  should have its own issue or a line in the pull request body.
- Not tested: the `202` after 20 s; the guards in `oauth.rs` and in the queued-job and autoscale writers; the 100 ms
  early end of a batch; rollback with an older binary; the index build on a large cold database.
- The web edits have no test. A refused fleet save shows the general `revision_conflict` text ("The machine changed
  since this page loaded"), which does not fit a pool being deleted.
- A deletion can no longer be abandoned with "resume". A pool whose runner clean-up keeps failing stays `deleting`.
- A pool that an older version left `deleting` with a live workload gets a `409` that says to scale it to zero, which
  is refused too. It has to wait for the workload to end.

No UI surface (`uiSurface: false`): U is N/A.
