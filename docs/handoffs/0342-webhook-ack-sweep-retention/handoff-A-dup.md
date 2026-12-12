# Handoff-A-dup: Phase 7 - #342 + #343: ack first, sweep, prune only processed payloads  (anti-duplication gate)

**Date:** 2026-12-12
**Branch:** fix/342-webhook-ack-sweep-retention
**Diff base:** 82656bc   **Diff head:** 86633b0
**Reuse map:** handoff-A.md (rulings 1-8; no survey.md)
**Verdict:** PASS

## Summary
F extended the objects the map named and built no parallel path. Each of A's Phase 3 rulings is met in the diff. The only new module is `webhooks/sweep.rs`, which ruling 3 asked for, and it calls the shared functions instead of duplicating them.

## Checks against the map
- **Stored-delivery dispatch (ruling 1):** `process_stored` was extracted from `retry` into `webhooks.rs`. `retry`, the background processor (`process_offered`) and the sweep (`sweep_one`) all use it. It keeps the `signature_valid` guard and routes GitLab rows through `gitlab::recorded_connection` to `gitlab::reprocess`. No second dispatch exists, and the sweep never calls `process` directly.
- **Placement (rulings 2, 3):** the sweep runs in the API process, as a child module of `webhooks`. One task (`select!` over a bounded mpsc channel and a sweep interval) is started from `main` through `AppState::start_webhook_processor`, the same place as the speed refresher. `receive` uses a non-blocking `try_send`.
- **Mark functions (ruling 4):** a single `mark_delivery_processed` and a single `mark_delivery_failed`. `mark_delivery_failed` now also writes `attempts` and `next_attempt_at`. `receive_gitlab` still uses both unchanged. The migration uses the `attempts`/`next_attempt_at` names from `github_runner_cleanup`, and there is no `last_error`. The backoff has the same shape (30 s doubling, 1 h cap) and is defined in the API module. The reconciler's function was not touched.
- **Retention (ruling 5):**
  - Whole-row deletion is the existing `RetentionTable::WebhookDeliveries` const with `status='processed'` added.
  - The payload clear is one new closed `const` run through the existing `delete_in_batches`, so there is no second batch loop.
  - Shared consts `WEBHOOK_RETENTION_DAYS_KEY` and `DEFAULT_WEBHOOK_RETENTION_DAYS` live in `gridops_core::retention`. They are used by both `resources.rs` and the reconciler, which removes the duplicated default of 90.
- **Indexes (ruling 6):** two partial indexes, referenced by name with `INDEXED BY`.
- **Marker (ruling 7):** the `lastWebhookSweepAt` settings row is written by the sweep and read by the reconciler through `setting_exists`. This follows the existing `last*At` marker pattern, with no new table and no IPC.
- **Visibility (ruling 8):** the overview alert sits next to `failed_webhooks` with the same installation scoping. It adds no new endpoint or metric surface.

## Findings
| # | Severity | File:line | Finding | Suggested fix |
|---|---|---|---|---|
| 1 | warn | `crates/gridops-api/src/webhooks.rs:~105-125` and `crates/gridops-reconciler/src/main.rs` (`github_cleanup_backoff_ms`) | The backoff is implemented twice, once in SQL and once in Rust. A ruling asked for the same shape without moving the reconciler's function, so this is deliberate, not drift. | Optional follow-up: share one backoff helper in `gridops-core`. |
| 2 | warn | `crates/gridops-api/src/webhooks.rs` (`receive_gitlab` path) | GitLab keeps in-request processing, as ruled. Its leftover rows are swept through `process_stored`, so there is no parallel path. | None. |

No duplication; extension is clean. No architectural drift from the rework.

## Notes for F
None (PASS).
