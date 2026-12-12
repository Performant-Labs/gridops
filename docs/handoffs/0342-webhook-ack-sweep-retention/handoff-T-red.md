# Handoff-T-red: Phase 4 - #342 + #343: acknowledge webhooks first, sweep leftovers, prune only processed payloads

**Date:** 2026-12-12
**Branch:** fix/342-webhook-ack-sweep-retention (head 40e2629; only the eight test files below are staged)
**Brief / wireframe reviewed:** docs/handoffs/0342-webhook-ack-sweep-retention/brief.md, docs/handoffs/0342-webhook-ack-sweep-retention/handoff-A.md (PASS). Wireframe: N/A.

## A precondition
Confirmed: A returned **PASS** on the plan (Phase 3), with 0 blocks and 11 warns. These tests apply the rulings that bear on tests, including all four of A's "Pin these rulings" items:
- the GitLab sweep test (ruling 1);
- an unsigned `received` row is never swept (finding 9);
- the index names appear in the plans (ruling 6);
- no payload is cleared before the sweep marker exists (ruling 7).

A's T notes on existing tests are applied as well. The contract tests that read a webhook's effects right after the 202 now wait for the delivery to settle. `expected()` inserts `processed` webhook rows. `each_retained_table_keeps_its_own_window` no longer ties `webhookRetentionDays` to row deletion.

## Contract the tests fix (F must provide these names)
**Core (`gridops_core::retention`):**
- `pub const WEBHOOK_PAYLOAD_CLEAR_BATCH: &str` is the closed payload-clear statement. It binds `(cutoff_millis, batch_size)`, like `prune_batch()`.
- `pub async fn clear_webhook_payloads(pool: &SqlitePool, cutoff_millis: i64, batch_size: i64, max_batches: u32) -> Result<u64, sqlx::Error>` runs that statement through `delete_in_batches` (ruling 5b). It returns the number of payloads cleared.
- `RetentionTable::WebhookDeliveries.prune_batch()` deletes only `status='processed'` rows.

**Index names (migration 0060), both partial, on `received_at`:**
- `webhook_deliveries_processed_received_idx` with `WHERE status='processed'`, used by the row prune;
- `webhook_deliveries_payload_prune_idx` with `WHERE status='processed' AND payload IS NOT NULL`, used by the clear.

Each plan must read `SEARCH webhook_deliveries USING [COVERING ]INDEX <name> (received_at<?)` and contain no `SCAN` step. Ruling 6 allowed a composite index; I chose partial indexes, so the existing `(<column><?)` shape of `expected()` holds (decisions.md).

**Columns (migration 0060):** `attempts INTEGER NOT NULL DEFAULT 0` and `next_attempt_at INTEGER`, as ruling 4 names them. A NULL `next_attempt_at` means the row is due.

**Settings keys:**
- `webhookRetentionDays` defaults to **14**, both in the settings read and in the reconciler.
- `lastWebhookSweepAt` is the marker that each sweep pass upserts into `settings`. Any value counts as "the sweep has run".

**API (`gridops-api`):**
- `webhooks::sweep` is a child module of `webhooks`, visible to its sibling test modules. It holds `run_pass(&AppState)`, an async fn that runs one sweep pass. Its result is `Result<T, E>` with `E: Debug`, and the tests accept any `T`, so F can return a report.
- `AppState::start_webhook_processor(&self)` starts the one background task (channel plus sweep interval). `main` calls it. The tests ignore its return value.
- The sweep's first pass runs when the task starts. Without that, a restart doesn't pick up leftovers within the test's 15 s.

**Overview alert:**
- The alert has `href: "/webhooks"`, and its title contains `waiting` and starts with `"1 webhook delivery "` when the count is 1.
- It counts `received` rows older than the grace, with the same installation scoping as `failed_webhooks`.

**Values the tests assume but do not name:**
- The grace is under one hour: a row received an hour ago is due, and one received just now is not.
- The retry limit is between 2 and 30 attempts.
- A pass takes at least 3 due rows.
- The backoff after the first failure is later than "now".

## Tests authored

### Core: `crates/gridops-core/tests/retention.rs`
| Test | What it pins | Tier, and why |
|---|---|---|
| `every_retention_batch_finds_its_rows_through_its_cutoff_index` (changed) | The `WebhookDeliveries` entry of `expected()` now inserts `processed` rows with a payload and pins `webhook_deliveries_processed_received_idx`. Today, adding `status='processed'` makes the planner pick `webhook_deliveries_status_idx` plus a temp B-tree, which is A's hazard. | Unit against the real planner, the only place the plan is visible. |
| `the_webhook_row_prune_deletes_only_processed_deliveries` (new) | Req 7/8: an old `received` or `failed` row survives the row prune, and an old `processed` row goes. | Integration on the real schema; the statement is the unit. |
| `the_webhook_payload_clear_empties_only_old_processed_payloads_oldest_first` (new) | Req 6/7/10: the clear empties only payloads of `processed` rows before the cutoff, with the cutoff itself exclusive. It works oldest first, `batch_size * max_batches` per call, and returns the count. Every row stays. `received`/`failed` payloads stay, and an already-cleared row isn't recounted. | Same as above. |
| `the_webhook_payload_clear_finds_its_rows_through_its_partial_index` (new) | Req 10, ruling 6: the clear's plan searches `webhook_deliveries_payload_prune_idx (received_at<?)`, with no `SCAN`. | Planner. |
| `a_tables_prune_takes_only_its_rows_older_than_the_cutoff_oldest_first` (unchanged; its webhook rows are now `processed` through `expected()`) | Strict cutoff, batches and isolation, as before. | — |

### Reconciler: `crates/gridops-reconciler/src/snapshot_retention_tests.rs`
| Test | What it pins | Tier, and why |
|---|---|---|
| `WEBHOOKS` harness row (changed) | Inserts `processed` rows with a payload, so the cap and isolation tests still exercise the webhook row prune. | — |
| `each_retained_table_keeps_its_own_window` (changed) | Req 8: processed rows keep 90 days, even with `webhookRetentionDays` 10 stored. This is today's coupling inverted. | Integration through `cleanup_retention`. Window wiring lives in the reconciler. |
| `only_processed_webhook_payloads_are_cleared_after_the_setting_and_their_rows_after_90_days` (new) | Reqs 6-9, end to end. Rows of `failed`, `processed` and `received` are aged 13, 15 and 91 days. The 14-day default clears only processed-15's payload, and the 90-day limit deletes only processed-91. A stored 30 days is respected (processed-29 is kept, processed-31 is cleared). | Same. |
| `no_webhook_payload_is_cleared_before_the_sweep_has_run` (new) | Req 11, ruling 7: there is no clear without `lastWebhookSweepAt`, and the clear runs once it is set. | Same. |
| `a_pass_clears_at_most_batch_size_times_max_batches_webhook_payloads` (new) | Req 10: one pass clears at most 20,000 payloads, oldest first, from 20,001 old ones. | Same. It takes about 1 s. |
| `a_failing_webhook_payload_clear_does_not_stop_the_rest_of_the_cleanup` (new, **guard**) | A clear refused by a trigger is logged. `cleanup_retention` still returns `Ok`, and the other prunes still run. It passes today, because no clear exists yet. It catches a `?` on the clear. | Same. |

### API in-crate: `crates/gridops-api/src/webhooks/sweep_tests.rs` (new; mounted in `webhooks.rs` by a T-owned `#[cfg(test)] mod sweep_tests;`)
The tests use a real `AppState` over a temp database, with the GitHub webhook secret sealed in `runtime_secrets` and the real public and session routes. A trigger that refuses inserts into `installations` makes processing of an `installation` event fail.

| Test | What it pins | Tier, and why |
|---|---|---|
| `a_delivery_is_acknowledged_and_recorded_without_being_processed` | Req 1: the response is 202 with `accepted: true`. The row is `received` with its payload, 0 attempts and no error, and nothing has been processed, even though processing would fail. Today the row is already `failed` and the body says `"processing":"failed"`. | In-crate through the router. This is the cheapest tier where `receive` and the database are both real. |
| `the_background_processor_processes_an_acknowledged_delivery` (**compile-RED only**) | Req 2: once the processor is started, a posted delivery ends `processed` within 10 s and its effect exists. At runtime it passes today, because processing is still inline. It's the regression guard that ack-first still processes. | Same. |
| `the_sweep_retries_a_failed_delivery_after_its_backoff_until_it_is_processed` | Req 3: the first failure leaves the row `failed` with 1 attempt, the error kept, the payload kept and `next_attempt_at` in the future. A pass before the backoff ends changes nothing. Once due and fixed, the row ends `processed` with `error` NULL. | Same. |
| `the_sweep_gives_up_after_the_last_attempt_and_keeps_the_delivery_failed` | Req 3: the test runs 40 passes, each made due. Attempts plateau between 2 and 30 by pass 30, and the row stays `failed` with its error and payload. | Same. |
| `the_sweep_takes_only_signed_received_deliveries_past_the_grace_and_due_failed_ones` | Req 3, finding 9: the pass takes an old signed `received` row and a due `failed` row. It leaves alone a fresh `received` row (grace), an unsigned one, a not-yet-due `failed` one, and `processed`, `rejected` and `dismissed` rows. | Same. |
| `the_sweep_replays_leftover_deliveries_oldest_first` | Req 3: three events for one installation, inserted newest first, are replayed in age order, so the newest login stands. | Same. |
| `each_sweep_pass_records_that_the_sweep_has_run` | Ruling 7: `lastWebhookSweepAt` is written by a pass, including an empty one. | Same. |
| `the_overview_alerts_on_deliveries_waiting_past_the_grace` | Req 5, ruling 8: one waiting alert counts 1. A fresh row and a row of an installation the user can't see aren't counted. | Same, through `/api/v1/overview`. |

### API in-crate: `crates/gridops-api/src/webhooks/gitlab_tests.rs`
- `Harness` keeps its `AppState` (a new `state` field) so the sweep can run.
- **New: `a_failed_delivery_is_swept_through_the_gitlab_arm`** (ruling 1, the mirror of `a_failed_delivery_is_retried_through_the_gitlab_arm`):
  - A GitLab delivery that failed inside the request has 1 attempt.
  - When it is made due and swept, it ends `processed`, with the job recorded and its tags.
  - Both lookups went to instance A.

### API binary: `crates/gridops-api/tests/fleet_http/webhooks.rs` (new) and `fleet_http.rs`
- `Fixture::restart` is split into `stop()` and `start_again()`, so a test can write while the API is down. `restart` keeps its behaviour; its 4 tests still pass.

| Test | What it pins | Tier, and why |
|---|---|---|
| `a_delivery_left_received_when_the_api_stopped_is_processed_after_it_restarts` | Req 4, and req 3 "on deploy": with the API stopped, a signed `received` row received an hour earlier is written. After a restart it ends `processed` within 15 s, and its effect exists. This also pins that `main` starts the processor and that the first pass runs at startup. | Binary. Only the real `main` shows the startup wiring. |
| `webhook_retention_is_fourteen_days_unless_a_value_is_stored` | Req 9: `GET /api/v1/settings` gives 14 with nothing stored, and 45 once 45 is stored. | Binary, beside the existing settings tests. |

### API binary: `crates/gridops-api/tests/control_plane_contracts.rs` (guards, changed)
- `ApiFixture::settled_delivery` waits up to 10 s for a delivery to leave `received`.
- It is used before the effects are read in `a_workflow_job_webhook_syncs_an_org_scope_repository_instead_of_rejecting_it` (`delivery-unsynced`), and in the two re-run tests (`delivery-rerun`, `delivery-late-attempt-1`, `delivery-stale-queued`, `delivery-rerun-job`).
- These guards pass today. They are what makes them hold after ack-first, and mutation M9 shows they catch a missing processor.

### Not authored, by design (Phase 6 review)
- **One processor at a time** and no new write-lock pressure. This is structural: one task owns the channel and the interval (ruling 3).
- **The per-pass log line.**
- **The doc, UI label and comment updates** of finding 11.
- **Batch size per pass.** It's pinned only as "at least 3".
- **Whether `rejected`/`dismissed` rows are ever pruned.** This is finding 10, an open question for O and the operator, so no test pins it either way.
- **Whether a manual `retry` counts as an attempt.** A's hedge leaves it to F.

## RED confirmation
All runs used the run's build prefix and process guard. `cargo fmt --all -- --check` is clean (exit 0). Before each build I touched `crates/gridops-core/src/db.rs`, so the `sqlx::migrate!` embed was rebuilt.

**1. Compile RED on the real tree (40e2629 plus the staged tests), on exactly the missing names:**
```
cargo test -p gridops-core --test retention --no-run
error[E0425]: cannot find function `clear_webhook_payloads` in module `retention`  --> crates/gridops-core/tests/retention.rs:526:20 (also :537, :542)
error[E0425]: cannot find value `WEBHOOK_PAYLOAD_CLEAR_BATCH` in module `retention` --> crates/gridops-core/tests/retention.rs:558:35
error: could not compile `gridops-core` (test "retention") due to 4 previous errors

cargo test -p gridops-api --bin gridops-api --no-run
error[E0432]: unresolved import `super::sweep`                --> crates/gridops-api/src/webhooks/sweep_tests.rs:38:5
error[E0433]: cannot find `sweep` in `super`                  --> crates/gridops-api/src/webhooks/gitlab_tests.rs:1610:32
error[E0599]: no method named `start_webhook_processor` found for struct `AppState` --> crates/gridops-api/src/webhooks/sweep_tests.rs:313:30
error: could not compile `gridops-api` (bin "gridops-api" test) due to 3 previous errors
```
While the RED stands, none of the `gridops-api` bin's 205 in-crate tests compile. That's the same accepted cost as #222's reconciler binary: the module and method are the first things F adds. `gridops-core --lib` still builds and passes (453 passed).

**2. Runtime RED on the real tree, for the suites that compile today:**
```
cargo test -p gridops-reconciler --bin gridops-reconciler          -> 183 passed; 4 failed
each_retained_table_keeps_its_own_window: processed webhook rows keep 90 days whatever webhookRetentionDays says
  left: []  right: [1789276413720]
only_processed_webhook_payloads_..._after_90_days: 14 days by default: processed-15 loses its payload, processed-91 its row
  left: [("failed-13", true), ("failed-15", true), ("processed-13", true), ("processed-15", true), ("received-13", true), ("received-15", true)]
  right: [("failed-13", true), ("failed-15", true), ("failed-91", true), ("processed-13", true), ("processed-15", false), ("received-13", true), ("received-15", true), ("received-91", true)]
no_webhook_payload_is_cleared_before_the_sweep_has_run: once the sweep has run
  left: [("processed-20", true)]  right: [("processed-20", false)]
a_pass_clears_at_most_batch_size_times_max_batches_webhook_payloads: one pass clears the 20000 oldest of 20001 old payloads, no more
  left: (20001, Some(1794456811796))  right: (1, Some(1794456811796))

cargo test -p gridops-api --test fleet_http -- webhooks:: restart   -> 4 passed; 2 failed
webhook_retention_is_fourteen_days_unless_a_value_is_stored: 14 days by default   left: Number(90)  right: Number(14)
a_delivery_left_received_when_the_api_stopped_is_processed_after_it_restarts: within 15 s of the API starting
  left: "received"  right: "processed"

cargo test -p gridops-api --test control_plane_contracts            -> 42 passed (guards)
```
The second test's failure is the brief's own RED: today's prune deletes `failed-91` and `received-91` by age, whatever their status.

**3. Runtime RED behind the compile RED, on stub A.** Stub A was a throwaway, never staged. It adds only the names: migration 0060 with the two columns only and no indexes, the clear const, a no-op `clear_webhook_payloads`, a no-op `sweep::run_pass` and a `start_webhook_processor` returning `None`. Everything else is today's behaviour.
```
core retention: 6 passed; 4 failed
  every_retention_batch_...: the webhook_deliveries batch must search it through webhook_deliveries_processed_received_idx:
    ["SEARCH webhook_deliveries USING INTEGER PRIMARY KEY (rowid=?)", "LIST SUBQUERY 1",
     "SEARCH webhook_deliveries USING COVERING INDEX webhook_deliveries_received_idx (received_at<?)", "CREATE BLOOM FILTER"]
  the_webhook_row_prune_deletes_only_processed_deliveries: left: []  right: [("failed", …, true), ("received", …, true)]
  the_webhook_payload_clear_empties_...: two batches of two  left: 0  right: 4
  the_webhook_payload_clear_finds_its_rows_through_its_partial_index:
    ["SEARCH webhook_deliveries USING INTEGER PRIMARY KEY (rowid=?)", "LIST SUBQUERY 1",
     "SEARCH webhook_deliveries USING INDEX webhook_deliveries_status_idx (status=?)", "USE TEMP B-TREE FOR ORDER BY"]
api webhooks:: : 7 of the 8 sweep_tests fail, plus the GitLab sweep test
  a_delivery_is_acknowledged_...: recorded, not processed: {"accepted":true,"processing":"failed"}
    left: Delivery { status: "failed", error: Some("… installations refused by the test"), … }  right: Delivery { status: "received", error: None, … }
  the_sweep_retries_...: left: ("received", 0, true)  right: ("failed", 1, true)
  the_sweep_gives_up_...: the delivery stays failed with its error and payload: Delivery { status: "received", … }
  the_sweep_takes_only_...: old-received is swept  left: ("received", false)  right: ("processed", true)
  the_sweep_replays_...: first  left: "received"  right: "processed"
  each_sweep_pass_records_...: the pass is recorded
  the_overview_alerts_...: one waiting alert: []  left: 0  right: 1
  a_failed_delivery_is_swept_through_the_gitlab_arm: the failure in the request is one attempt  left: 0  right: 1
  the_background_processor_processes_an_acknowledged_delivery: ok (compile-RED only, as stated above)
```
Every failure is an assertion failure, and none is a setup error.

**4. The tests can pass, and they catch mutations (stub B, a throwaway, never staged).** Stub B is a working sketch:
- migration 0060 with the columns and the two partial indexes;
- the `status='processed'` prune;
- the clear through `delete_in_batches`;
- the reconciler on a fixed 90 days, a default of 14 and the marker gate;
- the settings default of 14 and the overview alert;
- ack-first `receive` with `try_send`, and a shared `process_stored` that dispatches GitLab through `recorded_connection`;
- `mark_delivery_failed` writing `attempts`/`next_attempt_at` (30 s doubling, capped at 1 h), and `mark_delivery_processed` clearing `error`;
- `sweep.rs` (`LIMIT 25`, grace 60 s, 8 attempts, the marker) with one `select!` task, started in `main`.

With stub B every suite passes:
- core `retention` 10/10;
- reconciler 187/187;
- `gridops-api` bin 205 passed (4 ignored as before);
- `control_plane_contracts` 42/42;
- `fleet_http -- webhooks:: restart` 6/6.

`cargo clippy -p gridops-core -p gridops-api -p gridops-reconciler --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` (toolchain 1.98.1, as in CI) is clean.

**Finding for F (A's hazard confirmed):** with both partial indexes in place, the plain statements still plan through `webhook_deliveries_status_idx` plus a temp B-tree, and both plan tests fail. Stub B passed only once each inner `SELECT` named its index with `INDEXED BY webhook_deliveries_processed_received_idx` / `INDEXED BY webhook_deliveries_payload_prune_idx`. F may find another way, but the plan tests decide.

**Mutations.** Each was applied alone to stub B and then reverted:

| # | Mutation | Caught by (exact output) |
|---|---|---|
| M3 | The sweep and `process_stored` ignore `signature_valid` | `the_sweep_takes_only_…`: `unsigned-received is left alone` |
| M4 | No grace (`received_at < now+1h`) | `the_sweep_takes_only_…`: `fresh-received is left alone` |
| M5 | `ORDER BY received_at DESC` | `the_sweep_replays_leftover_deliveries_oldest_first` (login ≠ `third`) |
| M6 | No retry limit | `the_sweep_gives_up_…`: `the delivery is retried, a bounded number of times: [1, 2, …, 40]` |
| M7 | The sweep calls GitHub `process` for every row (no GitLab dispatch) | `a_failed_delivery_is_swept_through_the_gitlab_arm` |
| M8 | The reconciler clears without the marker | `no_webhook_payload_is_cleared_before_the_sweep_has_run`: `before the sweep has run` |
| M9 | `main` never starts the processor | `fleet_http` restart test: `within 15 s of the API starting left: "received"`. All three settled-wait contract tests fail. |
| M10 | `mark_delivery_processed` keeps `error` | `the_sweep_retries_…`: `Delivery { status: "processed", error: Some("… installations refused by the test") … }` |
| M11 | The overview counts rows with no grace | `the_overview_alerts_…`: `it counts the one stale delivery: 2 webhook deliveries are waiting` |
| M12 | No backoff (`next_attempt_at = now-1`) | `the_sweep_retries_…`: `retried before its backoff` |
| M13 | The clear drops `status='processed'` and its `INDEXED BY` | `the_webhook_payload_clear_finds_its_rows_through_its_partial_index` (plan through `webhook_deliveries_received_idx`), and `the_webhook_payload_clear_empties_…`: `the four oldest processed payloads went first` |

Afterwards:
- `git status --short` shows only the eight staged test files.
- `crates/gridops-api/src/{main,resources,state}.rs`, `crates/gridops-core/src/retention.rs`, `crates/gridops-reconciler/src/main.rs` and `migrations/` have no diff from HEAD.
- `webhooks.rs` differs only by the staged test mount.
- The stub files (`webhooks/sweep.rs`, `0060_*.sql`) and the scratch mutation script are deleted.

## Notes for F
- **Partial indexes need `INDEXED BY`, or an equivalent.** See the finding above. Building them reads every row in production; A's deploy note applies.
- **Count every failed processing as one attempt, including the inline GitLab failure.** The tests expect 1 after the first failure. Use one `mark_delivery_failed` (ruling 4).
- **`mark_delivery_processed` must clear `error`,** because the sweep's success path checks `error: None`.
- **`AppState::new` must not start processing.** The ack test relies on nothing processing until `start_webhook_processor` is called. If the queue is full or has no consumer, `receive` must still answer 202.
- **Run the first sweep pass at task start** (a `tokio::time::interval` ticks at once). The restart test allows 15 s.
- **The overview alert title** must start `"1 webhook delivery "` and contain `waiting` for one row (for example "1 webhook delivery is waiting to be processed").
- **`tests/a11y/api-fixtures.json` still holds `"webhookRetentionDays": 90`.** It's a recorded fixture, not a default; U/S can decide whether to refresh it.
- **Evidence.** In Phase 6 I'll add to `evidence.md` the unchanged-source facts these tests rely on:
  - `payload` is nullable (`0001_initial.sql:211`);
  - `webhook_deliveries_status_idx` exists (`0001:218`), which is why the planner needs steering;
  - `receive_gitlab` marks failures through the shared `mark_delivery_failed` (`webhooks/gitlab.rs:125`);
  - `stored_i64` reads the settings row as a JSON number.

## Ready for F
**RED is valid.**
- **Compile RED** is on exactly the four missing names (`clear_webhook_payloads`, `WEBHOOK_PAYLOAD_CLEAR_BATCH`, `webhooks::sweep::run_pass`, `AppState::start_webhook_processor`), in two binaries.
- **Runtime RED** shows in 6 tests on the real tree and in every compile-RED test but one on stub A. That one, the background-processor guard, is stated as compile-RED only.
- **Every test can pass.** Stub B passes all affected suites, and clippy is clean.
- **Each new behaviour is guarded by a named mutation.**

F may implement against these tests.
