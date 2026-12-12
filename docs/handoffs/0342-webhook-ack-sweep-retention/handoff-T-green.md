# Handoff-T-green: Phase 7 - #342 + #343: acknowledge webhooks first, sweep leftovers, prune only processed payloads

**Date:** 2026-12-12
**Branch:** fix/342-webhook-ack-sweep-retention
**Issue:** #342 (and #343, epic #346)
**Handoff-F reviewed:** docs/handoffs/0342-webhook-ack-sweep-retention/handoff-F.md
**Handoff-T-red:** docs/handoffs/0342-webhook-ack-sweep-retention/handoff-T-red.md

## Test repair (mine, test-only)
F flagged three `crates/gridops-core/tests/fleet_schema.rs` upgrade guards that list every column a migration appends. Migration 0060 adds `webhook_deliveries.attempts` and `next_attempt_at`, so they failed (14/17). I changed:
- `ADDED_BY_0050`: size 5 -> 6, plus the `webhook_deliveries` clauses (`attempts INTEGER NOT NULL DEFAULT 0`, `next_attempt_at INTEGER`).
- `LEGACY_ADDED_COLUMNS` and `FLEET_ADDED_COLUMNS`: the `webhook_deliveries` entry.
- The inline list in `the_0048_rebuild_keeps_every_target_and_reference`: the same entry.
Staged by explicit path. No production code touched.

## GREEN confirmation
- `cargo test -p gridops-core` (all suites): all ok. `fleet_schema` 17/17, `retention` 10/10.
- `cargo test -p gridops-reconciler --bin gridops-reconciler`: 187 passed.
- `cargo test -p gridops-api --bin gridops-api`: 205 passed, 4 ignored (as before). Includes `webhooks::sweep_tests::*` and the GitLab sweep test (48 `webhooks` tests re-run alone: all ok).
- `cargo test -p gridops-api --test control_plane_contracts`: 42 passed.
- `cargo test -p gridops-api --test fleet_http`: see the flake note. Both new tests (`webhooks::a_delivery_left_received_when_the_api_stopped_is_processed_after_it_restarts`, `webhooks::webhook_retention_is_fourteen_days_unless_a_value_is_stored`) pass in every run.
- Behaviour check: T-red showed the retention and ack tests RED on today's code (assertions, not setup errors); T-red's mutation M9 showed the contract guards catch a missing processor. The tests assert the status and payload of rows, not internals.

## Tier 1 results
| Check | Result |
|---|---|
| `cargo fmt --all -- --check` | exit 0, PASS |
| `cargo +1.98.1 clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` | exit 0, PASS |
| Build / existing tests | PASS, apart from the load flake below |
| Server start | PASS: the binary test `a_delivery_left_received...` starts the real `main` and processes after restart |
| Frontend lint/typecheck | not run: no `node_modules` (also F's note); the change is a label and one `description` prop |

**Flake note (advisory, not a blocker).** A full-workspace `fleet_http` run showed 1 failure per run, a different test each time: `host_delete::a_retired_machine_is_deleted...`, then `uncertain::an_unconfirmed_start_is_cleaned_by_placement...`, then `busy_database::a_database_held_past_the_busy_timeout...` and `release_preflight::...cannot_operate...` ("database is locked"). The host's load average was about 50 on 16 cores from other runs. Each of those tests passes when re-run on its own (24/24 for the affected modules plus the new webhook tests, and host_delete twice). None involves webhooks. I did not run the base commit under the same load, so I can't prove they pre-exist; if they recur on an idle host, F should look at the processor's first-pass/marker write against the `busy_database` lock timing.

## Tier 2 results
- Coverage per criterion: PASS (table below).
- Test quality: PASS. Each test names a behavior; sit at the cheapest tier (planner/unit for plans, in-crate for handler and sweep, binary only for startup wiring). The suite is proportionate; no redundant test found.
- Type safety: Rust, clippy clean; no `any`-style issues.
- Error handling: PASS. Bad signature stays rejected (existing tests), a failing payload clear doesn't fail cleanup (guard test), a failed processing keeps its error and attempts.
- Data integrity: PASS. Row prune deletes only `processed`; payload clear touches only `processed` rows past the cutoff; counters are updated atomically in one UPDATE.
- API contract: PASS. 202 `{accepted:true}`. The `"processing":"failed"` field is gone from the GitHub 202 body; F reports nothing in the repo reads it.
- Security: PASS. Signature check unchanged; unsigned rows are never offered or swept.
- Migration safety: PASS. 0060 is additive (two ADD COLUMNs with a constant default, plus two partial indexes); `fleet_schema` now guards it. Index build time on a production-size database is unmeasured (F's deploy note).
- Playwright: N/A, no UI surface test change run. Not run.
- Evidence appendix: `evidence.md` already lists the unchanged-source facts the tests rely on (nullable payload, status index, GitLab marks, `reprocess` refusing `unmatched`, setting fallbacks, `cleanup_retention` per pass). The `fleet_schema` repair relies on nothing outside the diff.

## Acceptance criteria status
| Criterion | Status | Backing test |
|---|---|---|
| Ack first, 202, recorded `received`, processing not run | PASS | `sweep_tests::a_delivery_is_acknowledged_and_recorded_without_being_processed` |
| Background processing | PASS | `the_background_processor_processes_an_acknowledged_delivery`, the `control_plane_contracts` guards |
| Sweep retries with backoff, gives up with attempts kept | PASS | `the_sweep_retries_a_failed_delivery_after_its_backoff...`, `the_sweep_gives_up_after_the_last_attempt...` |
| Sweep grace, signed only, oldest first | PASS | `the_sweep_takes_only_signed_received...`, `the_sweep_replays_leftover_deliveries_oldest_first` |
| Restart safety / existing rows on deploy | PASS | `fleet_http::webhooks::a_delivery_left_received_when_the_api_stopped_is_processed_after_it_restarts` |
| Visibility | PASS | `the_overview_alerts_on_deliveries_waiting_past_the_grace` |
| Payload clear only for processed rows older than the setting | PASS | core `the_webhook_payload_clear_empties_only_old_processed_payloads_oldest_first`; reconciler `only_processed_webhook_payloads_are_cleared_after_...` |
| received/failed never pruned, rows deleted only if processed and 90 days | PASS | `the_webhook_row_prune_deletes_only_processed_deliveries`; `each_retained_table_keeps_its_own_window` |
| Default 14 | PASS | `webhook_retention_is_fourteen_days_unless_a_value_is_stored` |
| Batches through an index (EXPLAIN QUERY PLAN) | PASS | `every_retention_batch_finds_its_rows_through_its_cutoff_index`, `the_webhook_payload_clear_finds_its_rows_through_its_partial_index` |
| Order: no clear before the first sweep pass | PASS | `no_webhook_payload_is_cleared_before_the_sweep_has_run` |
| Docs | PASS (read, not tested): `docs/webhooks.md`, README, CHANGELOG |

## Blocking issues
None.

## Advisory notes
- The load flake above (not reproducible in isolation).
- Finding 10 (`rejected`/`dismissed` rows never pruned) remains open for O and the operator.
- `tests/a11y/api-fixtures.json` still records `webhookRetentionDays: 90`, and the settings label changed to "Webhook payloads": U/S should check the settings page baseline.
- UI surface touched (settings label): hand off to U.
