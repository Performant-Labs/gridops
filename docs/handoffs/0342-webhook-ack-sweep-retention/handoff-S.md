# Handoff-S: Phase 8 - #342 + #343: acknowledge webhooks first, sweep leftovers, prune only processed payloads

**Date:** 2026-12-12
**Branch:** fix/342-webhook-ack-sweep-retention
**Issue:** #342 (and #343, epic #346)
**Brief:** docs/handoffs/0342-webhook-ack-sweep-retention/brief.md (diff base 82656bc, head 9fc8253)
**Handoff-T reviewed:** docs/handoffs/0342-webhook-ack-sweep-retention/handoff-T-green.md (and handoff-T-red.md)
**Handoff-A reviewed:** docs/handoffs/0342-webhook-ack-sweep-retention/handoff-A.md (Phase 3) and handoff-A-dup.md (Phase 7)
**Handoff-F reviewed:** docs/handoffs/0342-webhook-ack-sweep-retention/handoff-F.md
**Operator-facing report:** none (see "Visual surface")

## A precondition
Confirmed. handoff-A.md (up-front plan review) is PASS and handoff-A-dup.md (anti-duplication gate) is PASS. Neither has a block finding.

## T precondition
Confirmed. handoff-T-green.md reports "Blocking issues: None". Its one advisory is a load flake in a full `fleet_http` run; I did not reproduce it (see Quality audit).

## Visual-diff-tool precondition
Not applicable to this audit's scope, and the reason is stated here so it is not read as a skipped gate.
- The story is a Rust API, reconciler and schema change. Its whole rendered surface is two strings on an existing page: `src/routes/settings.general.tsx` renames the label "Webhook deliveries" to "Webhook payloads" (read-only and edit views), and gives that row a `description` prop. `SettingsRow` already takes `description`, and the sibling rows in the same form use it.
- There is no wireframe, preview or spec slice for it (A's handoff: "Wireframe: N/A"), and the repository has no visual-regression baselines (`toHaveScreenshot`, `-snapshots` folders). So there is no reference to diff against except the pre-change page.
- I could not have produced one anyway: the Chrome MCP tools are not in my tool list, ImageMagick `compare` is not on PATH, and the worktree has no `node_modules`, so the frontend cannot be built or rendered here.
- I did not substitute cascade or prose reasoning for a rendered diff. No visual verdict is given. The label and description were read in the diff only, and `tests/a11y/api-fixtures.json` was found to still record `webhookRetentionDays: 90` (a recorded fixture, not a default).
- If the operator treats the settings page as in scope for a rendered check, it is Settings > General > Retention at 360, 768 and 1280 after deploy. See Advisory notes, item 5.

No HTML report was written, because there are no screenshots to compare.

## Spec compliance
Checked against the brief's numbered requirements, the issue bodies of #342 and #343, and the operator-approved rule ("Approve 14 days"). Evidence is the diff read in full (production and test files), the docs, and the tests I re-ran (below).

| Req | What I checked | Compliant |
|---|---|---|
| 1 Ack first | `receive` verifies the signature, calls `record_delivery` (status `received`, payload) and answers 202 `{accepted:true}`, with no processing in the request. A duplicate id is answered 202 `duplicate:true` and recorded once. A bad signature is recorded, marked `rejected` and answered 401, and is never offered or swept. | YES. The brief says "rejected before anything is stored"; A finding 9 ruled that today's record-then-reject behaviour stays, because an existing test pins it and req 14 keeps it. It is documented. |
| 2 Background processing | `webhooks/sweep.rs`: one `tokio::spawn`ed loop over a bounded mpsc (capacity 1,024), `receive` uses a non-blocking `try_send`, and the receiver can be taken once (a second `start_webhook_processor` returns `None`). It processes through `process_stored`, which is `retry`'s dispatch extracted, with the same marks. One processor at a time, so no added write pressure. | YES |
| 3 Sweep | A pass takes signed `received` rows older than 60 s and `failed` rows with `attempts<10` and `next_attempt_at` due. It is oldest first, in batches of 25, at most 4 batches. Backoff is 30 s doubling to 1 h, computed in one atomic `UPDATE ... RETURNING attempts`. After the 10th attempt the row stays `failed` with its error, attempts and payload. Rows left at deploy (`attempts` 0, `next_attempt_at` NULL) are due at once. Choice of location (API process) recorded in decisions.md with A's dependency reason. | YES |
| 4 Restart safety | The sweep's first tick runs at startup. The binary-level test `a_delivery_left_received_when_the_api_stopped_is_processed_after_it_restarts` stops the real API, plants an hour-old `received` row, restarts, and sees it `processed`. | YES |
| 5 Visibility | One `tracing::info!` per pass that did work (processed / failed / gave up), and a `warn!` per failure. The overview gets the alert "N webhook deliveries are waiting to be processed", counting signed `received` rows older than the grace, with `failed_webhooks`' installation scoping. No fleet-health or metrics place reports webhook state, so the overview alert is the place, recorded in decisions.md (A ruling 8). | YES |
| 6 Payload clear | `WEBHOOK_PAYLOAD_CLEAR_BATCH` sets `payload=NULL` (the column is nullable) for `status='processed' AND payload IS NOT NULL AND received_at<?`. The row stays. | YES |
| 7 Never prune unprocessed | The clear and the row delete both require `status='processed'`. Tests cover `received` and `failed` at ages 13, 15 and 91 days, and at the core level. | YES |
| 8 Row deletion | `RetentionTable::WebhookDeliveries` now deletes only `processed` rows, through the reconciler's fixed `WEBHOOK_ROW_RETENTION_DAYS = 90`. | YES |
| 9 Default 14 | `DEFAULT_WEBHOOK_RETENTION_DAYS = 14` is used by both `resources.rs` (which had its own 90) and the reconciler (which had a second 90). A stored value is respected. UI label and description updated, `docs/webhooks.md` and CHANGELOG state it. The only other `90` is a recorded API fixture. | YES |
| 10 Batches | The clear runs through the existing `delete_in_batches` with `BATCH_SIZE` 500, `MAX_BATCHES` 40 and `BATCH_PAUSE`. Two partial indexes (migration 0060) are pinned by name with `INDEXED BY`. I applied all 60 migrations to a scratch SQLite and confirmed the new sweep and overview queries plan as `SEARCH ... USING INDEX webhook_deliveries_status_idx`, with no `SCAN`. Two plan tests in core assert the batch statements. | YES |
| 11 Order | The sweep upserts `lastWebhookSweepAt` after every pass. The reconciler's clear returns early until that row exists (test `no_webhook_payload_is_cleared_before_the_sweep_has_run`). Mechanism recorded in decisions.md and docs. The 90-day row delete is not gated, which A allowed. | YES |
| 12 Disk | No `VACUUM` in code. `docs/webhooks.md` says how an operator shrinks the file (stop, back up, `VACUUM`, start) and the free-space need. | YES |
| 13 Docs | New `docs/webhooks.md` covers ack-first, the sweep and retries, and the retention rule. README links it. CHANGELOG has an Upgrading entry (migration 0060, the default change) and two Fixed entries. I checked the doc's numbers against the code: batch 25 and 100 a pass, 30 s doubling to 1 h, 10 attempts (about 3 h; I summed the waits at 3.06 h), 500 per batch and 20,000 per pass, a save range of 1 to 3,650. All match. | YES |
| 14 Everything else unchanged | Signature checking, the event handlers, the other retention tables and `receive_gitlab` are untouched. One contract change: a GitHub 202 no longer carries `"processing":"failed"`, because processing has not happened yet. F reports that nothing in the repo reads it, and the OpenAPI file documents only the GitLab receiver. | YES |

Tests the brief lists, and where each is:
- 202 without processing: `sweep_tests::a_delivery_is_acknowledged_and_recorded_without_being_processed`. It uses an event whose processing would fail. The handler cannot wait on a processor, because none runs in that harness.
- Failed, then swept and `processed`; limit reached and stays `failed` with attempts: `the_sweep_retries_a_failed_delivery_after_its_backoff_until_it_is_processed`, `the_sweep_gives_up_after_the_last_attempt_and_keeps_the_delivery_failed`.
- Restart: the `fleet_http` binary test above.
- Grace: `the_sweep_takes_only_signed_received_deliveries_past_the_grace_and_due_failed_ones`.
- Retention matrix, 14 and 90 days, RED on today's code: core `the_webhook_row_prune_deletes_only_processed_deliveries` and `the_webhook_payload_clear_empties_only_old_processed_payloads_oldest_first`, reconciler `only_processed_webhook_payloads_are_cleared_after_the_setting_and_their_rows_after_90_days`. T-red's handoff records the retention tests as RED on the old code (runtime RED in the reconciler, compile or stub RED in core) and the background-processor guard as compile-RED only.
- Default 14: `webhook_retention_is_fourteen_days_unless_a_value_is_stored`.
- `EXPLAIN QUERY PLAN`: `every_retention_batch_finds_its_rows_through_its_cutoff_index`, `the_webhook_payload_clear_finds_its_rows_through_its_partial_index`.
- GitLab row swept through the GitLab arm (A ruling 1): `gitlab_tests::a_failed_delivery_is_swept_through_the_gitlab_arm`.

I re-ran, under the run's build environment:
- `cargo test -p gridops-core --test retention`: 10 passed.
- `cargo test -p gridops-api --bin gridops-api webhooks`: 48 passed.
- `cargo test -p gridops-reconciler --bin gridops-reconciler snapshot_retention`: 9 passed.
- `cargo test -p gridops-api --test fleet_http webhooks::`: 2 passed.

I did not re-run the full suites; T's and F's Tier 1 results stand.

## Quality audit
| Area | Result | Notes |
|------|--------|-------|
| API consistency | PASS | 202 `{accepted:true}`; duplicate stays 202 with `duplicate:true`; 401 on a bad signature; `retry` keeps its 400s (a processed row whose payload was cleared still answers "Webhook payload is unavailable." and is not marked failed). |
| Error handling | PASS | `process_stored`'s outer `Err` (unsigned, missing or invalid payload) is marked failed by the sweep, so a corrupt row uses up its attempts instead of returning every pass. A failing payload clear logs and does not fail the reconcile pass (guard test). A full queue leaves the row to the sweep. |
| UI/UX match to spec | N/A | See Visual surface. A label rename and one `description` prop on an existing component; props are in the alphabetical order the sibling rows use. Not rendered. |
| Accessibility | N/A | No new control or markup. The `description` prop is the same one other rows use. |
| Architecture gate | PASS | A Phase 3 PASS and A-dup PASS. All eight rulings are met in the diff: one `process_stored`, sweep in the API process, one task, one `mark_*` writer per status, `delete_in_batches` reused, shared consts in `gridops_core::retention`, the `settings` marker, overview alert. |
| Code organization | PASS | `sweep.rs` is one small module with its constants documented. No dead code, TODO, `dbg!`/`println!` or new `#[allow]` in the diff. `Processed::Failed { error, attempts }` is used. |
| Security | PASS | Signature check unchanged. Unsigned rows are never offered or swept (`signature_valid=1` in both statements). The retention SQL is closed `const`s with no runtime input. See advisory 1 for the retention gap on `rejected` rows. |
| Performance | PASS, with a deploy caveat | The sweep's due query reads only `received`/`failed` rows through the status index (`INDEXED BY` fails loudly if the index is missing). Payload clear and row delete walk partial indexes, so a batch reads no cleared or unprocessed rows. Migration 0060's two index builds each read the whole table once at deploy; unmeasured (advisory 2). |
| Visual regression | N/A | No VR suite in the repository. See Visual surface. |
| Naming consistency | PASS | `attempts`/`next_attempt_at` follow `github_runner_cleanup`. `lastWebhookSweepAt` follows `lastGithubSyncAt`. No host, tailnet, runner or link names in code, docs or commits (public repo). |
| Test quality (`testing/test-quality.md` §7) | PASS | See below. No "delete or merge" finding. |

### Test-quality audit (rubric §7)
Per test:
- Each one names a single behaviour in its doc comment, and its assertions are on stored state (status, payload presence, attempts, `lastWebhookSweepAt`), not on call counts or internals.
- The retention tests would fail if the targeted code broke. The row-prune test inserts one row per status at the same age, so dropping `status='processed'` leaves `failed` and `received` deleted and the assertion goes red. The clear test checks oldest-first order by inserting youngest first, a boundary row at exactly the cutoff, an already-cleared row, and the batch cap. T-red recorded 11 mutations (M3-M13), each caught, and the retention tests RED on the old code.
- The restart test starts the real binary, so it is the only test at the binary tier, and it proves wiring that the in-crate tests cannot.
- `control_plane_contracts.rs`'s `settled_delivery` polls state with a 10 s deadline. It is the minimum change needed now that processing is asynchronous, and the old assertions keep their meaning.
- The `fleet_schema.rs` edits are the same additive-column bookkeeping that migrations 0055 to 0057 made.

Suite:
- Proportionate. The suite is 8 sweep tests, 1 GitLab-arm test, 2 binary tests, 3 core retention tests and 4 reconciler tests, for new branches that are each named in the brief. The bulk of `sweep_tests.rs` is a fixture.
- Smells: no assertion-free or tautological test, no mock-shaped test, no snapshot test, no coverage padding.
- Overlap, advisory only: `a_pass_clears_at_most_batch_size_times_max_batches_webhook_payloads` (reconciler) overlaps core's max-batches check on the clear. It proves that the reconciler passes the real constants, the same pattern the file already uses for each table, so I left it. It inserts 20,001 rows, about 15 s for the 9-test module.

## Scope check
Exactly the brief's scope, plus the doc, UI and comment updates A's finding 11 listed. No extra packages. The only addition outside the brief's text is the overview alert's count of `received` rows, which req 5 asked for.

## Verdict

PASS. All fourteen requirements are met, A's rulings are met, the tests are valid and proportionate, and I found no blocking issue. The advisory notes below are for O and the operator, and none of them needs F.

## Advisory notes
1. **`rejected` and `dismissed` rows are never pruned, which is new (A finding 10, still open).** The brief's literal rule is built: "only for `processed`". Today those rows are deleted at 90 days. After this change they and their payloads stay for good, so this is the one place the change loses a bound that master had. `rejected` rows hold unauthenticated bodies of up to 25 MB from a public endpoint, and that is the brief's own "payload bytes stop growing" goal. Docs and CHANGELOG state it plainly ("`rejected` and `dismissed` deliveries are not pruned either"). I did not hold on it, because the operator's approved text says "only processed". Recommend O ask the operator and open a small follow-up that treats both as terminal like `processed`; the change is two `status IN (...)` predicates plus the indexes.
2. **Migration 0060's build time on production is unmeasured.** It creates two partial indexes, and each reads the whole 8.2 GB table once, overflow pages included, inside the migration's write lock at API start. The API would be slow to come up. Anything else writing to the database during that window can hit `busy_timeout`, which is the failure #340/#356 chased. A raised this as a deploy note and F repeated it in the CHANGELOG. I suggest timing it on a copy of production, or deploying when quiet, before the PR merges.
3. **No panic isolation in the processor.** One task owns all automatic processing, and its `JoinHandle` is dropped in `main` (the same as `start_speed_refresher`). A panic inside processing would end it until restart, and the overview would then show "N deliveries are waiting". The row would stay `received`, so it would be retried after restart. I found no `unwrap`, `expect` or `panic!` in the webhook processing code, so this is a hypothetical. A guard (log and respawn, or `catch_unwind`) is a possible follow-up.
4. **`webhookRetentionDays` accepts up to 3,650 but a processed row's payload goes at 90 days at the latest**, because the row delete is fixed at 90. The docs and the field's description say rows are removed after 90 days, so it is not hidden, but a value above 90 does nothing. A save-range cap of 90 would be the tidy fix.
5. **UI not rendered here.** Look at Settings > General > Retention (360, 768, 1280) after deploy. The new description is about 125 characters, longer than the sibling rows' (about 65), so it wraps to two lines on narrow screens. `tests/a11y/api-fixtures.json` still records `webhookRetentionDays: 90` as a fixture. The frontend change was not linted or type-checked by anyone (no `node_modules`); CI should do it.
6. **`fleet_http` flake under load (from T).** I ran only the two new webhook tests there, and they pass. T saw one unrelated failure per full run with the host's load average near 50, each passing alone, and did not run the base commit under the same load. If it recurs on an idle host, F should look at the processor's first-pass marker write against the `busy_database` lock timing.
7. **Two copies of one backoff shape** (SQL in `webhooks.rs`, Rust in the reconciler's `github_cleanup_backoff_ms`): A-dup's optional follow-up, not for this PR.
8. **The PR must close both issues**, as the brief says: `Closes #342` and `Closes #343`.
