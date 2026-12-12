# Evidence: #342 + #343

Source facts in unchanged code that the change relies on (F, Phase 6).

- **Fact:** `payload` is nullable, so the payload clear can set it to NULL with no column migration.
  **Source:** `migrations/0001_initial.sql:211`
  **Verbatim excerpt:**
  > 	`payload` text,

- **Fact:** a single-column index on `status` exists; the sweep's `DUE_DELIVERIES` names it with `INDEXED BY` (SQLite refuses to prepare the statement if it is gone).
  **Source:** `migrations/0001_initial.sql:218`
  **Verbatim excerpt:**
  > CREATE INDEX `webhook_deliveries_status_idx` ON `webhook_deliveries` (`status`);--> statement-breakpoint

- **Fact:** the GitLab receiver, which still processes inside its request, marks a failure through the shared `mark_delivery_failed`, so the inline GitLab failure counts one attempt and gets a backoff with no change to `gitlab.rs`.
  **Source:** `crates/gridops-api/src/webhooks/gitlab.rs:123-125`
  **Verbatim excerpt:**
  > Ok(()) => mark_delivery_processed(&state.database, &delivery_id).await?,
  > Err(error) => {
  > mark_delivery_failed(&state.database, &delivery_id, &error).await?;

- **Fact:** `gitlab::reprocess` refuses a delivery of the `unmatched` connection, so `process_stored` cannot process an unverified GitLab delivery even if its `signature_valid` guard were bypassed.
  **Source:** `crates/gridops-api/src/webhooks/gitlab.rs:151-155`
  **Verbatim excerpt:**
  > if connection_id == UNMATCHED {
  > return Err(ApiError::BadRequest(
  > "Only verified webhook payloads can be retried.".into(),
  > ));
  > }

- **Fact:** the reconciler reads a setting as a JSON number and falls back when it is missing or unreadable, so `webhookRetentionDays` unset means `DEFAULT_WEBHOOK_RETENTION_DAYS` (14).
  **Source:** `crates/gridops-reconciler/src/main.rs:4063-4072`
  **Verbatim excerpt:**
  > async fn setting_i64(database: &SqlitePool, key: &str, fallback: i64) -> i64 {
  > sqlx::query("SELECT value FROM settings WHERE key=?")
  > .bind(key)
  > .fetch_optional(database)
  > .await
  > .ok()
  > .flatten()
  > .and_then(|row| serde_json::from_str::<i64>(row.get::<&str, _>("value")).ok())
  > .unwrap_or(fallback)
  > }

- **Fact:** the settings read in the API falls back the same way, so the settings page shows 14 when nothing is stored.
  **Source:** `crates/gridops-api/src/resources.rs:6269-6271`
  **Verbatim excerpt:**
  > fn stored_i64(values: &HashMap<String, Value>, key: &str, fallback: i64) -> i64 {
  > values.get(key).and_then(Value::as_i64).unwrap_or(fallback)
  > }

- **Fact:** `cleanup_retention` (which now calls the payload clear) runs on every reconcile pass, including the pass where the runner manager is unavailable.
  **Source:** `crates/gridops-reconciler/src/main.rs:685-689` and `:746`
  **Verbatim excerpt:**
  > Err(error) => {
  > tracing::warn!(error = ?error, "runner manager unavailable; skipping runner reconciliation");
  > cleanup_retention(app).await?;
  >
  > cleanup_retention(app).await?;

- **Fact:** `ApiError` implements `Debug` (the sweep's `run_pass` error type, which T's tests format with `{:?}`) and converts from `sqlx::Error`.
  **Source:** `crates/gridops-api/src/error.rs:9` and `:75`
  **Verbatim excerpt:**
  > #[derive(Debug, Error)]
  >
  > impl From<sqlx::Error> for ApiError {
