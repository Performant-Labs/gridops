# Evidence: #344 (a), facts in unchanged code the change relies on

## F (Phase 6)

- **Fact:** every database connection turns foreign keys on and runs in WAL mode, so migration 0060's `ON DELETE CASCADE` from `repositories` really removes a deleted repository's scan rows (and its concerns), and a deferred transaction whose first statement writes holds the write lock from that statement on.
  **Source:** `crates/gridops-core/src/db.rs:30-33`
  **Verbatim excerpt:**
  > ```
  >     let options = SqliteConnectOptions::from_str(&format!("sqlite://{}", path.display()))?
  >         .create_if_missing(true)
  >         .foreign_keys(true)
  >         .journal_mode(SqliteJournalMode::Wal)
  > ```

- **Fact:** a write that hits `SQLITE_BUSY` is retried up to three more times a second apart by `retry_when_busy`, which the scan wraps each repository's write in.
  **Source:** `crates/gridops-reconciler/src/main.rs:615-629`
  **Verbatim excerpt:**
  > ```
  > async fn retry_when_busy<T, F, Fut>(mut write: F) -> Result<T>
  > where
  >     F: FnMut() -> Fut,
  >     Fut: std::future::Future<Output = Result<T>>,
  > {
  >     for _ in 0..3 {
  >         match write().await {
  >             Err(error) if database_busy(&error) => {
  >                 tokio::time::sleep(Duration::from_secs(1)).await;
  >             }
  >             result => return result,
  >         }
  >     }
  >     write().await
  > }
  > ```

- **Fact:** every `GitHubClient` request, including the new `try_get` and `try_scoped_installation_token`, carries the token as a bearer and asks for GitHub's JSON media type, so a file read answers `{encoding: "base64", content}` (which the scan decodes), and the path is appended to the API base as given (so the scan percent-encodes path segments itself).
  **Source:** `crates/gridops-core/src/github.rs:462-474`
  **Verbatim excerpt:**
  > ```
  > fn api_request(
  >     http: &reqwest::Client,
  >     base: &str,
  >     method: Method,
  >     path: &str,
  >     token: &str,
  > ) -> reqwest::RequestBuilder {
  >     let base = base.trim_end_matches('/');
  >     http.request(method, format!("{base}{path}"))
  >         .bearer_auth(token)
  >         .header("Accept", "application/vnd.github+json")
  >         .header("X-GitHub-Api-Version", API_VERSION)
  > }
  > ```

- **Fact:** the scan's repository filter (not archived, installation not suspended) is the GitHub sync's own.
  **Source:** `crates/gridops-reconciler/src/main.rs:1810-1812`
  **Verbatim excerpt:**
  > ```
  >         r#"SELECT repo.id,repo.installation_id,repo.owner,repo.name,repo.full_name
  >            FROM repositories repo JOIN installations i ON i.id=repo.installation_id
  >            WHERE repo.archived=0 AND i.suspended_at IS NULL
  > ```

- **Fact:** a job's `GridOps` runner is found by joining `workflow_jobs.runner_id` to `runners.github_runner_id` and the runner to its `workload_placements` row, as the speed check does; the scan's 30-day set uses the same two joins (as an `EXISTS`).
  **Source:** `crates/gridops-core/src/fleet_health/speed.rs:270-278`
  **Verbatim excerpt:**
  > ```
  >              JOIN runners r ON r.id = (
  >                     SELECT cand.id FROM runners cand
  >                      WHERE cand.github_runner_id = job.runner_id
  >                      ORDER BY cand.created_at DESC, cand.id DESC LIMIT 1)
  >              JOIN workload_placements p ON p.id = (
  >                     SELECT latest.id FROM workload_placements latest
  >                      WHERE latest.runner_id = r.id
  >                      ORDER BY latest.generation DESC, latest.updated_at DESC, latest.id DESC
  >                      LIMIT 1)
  > ```

- **Fact:** the 30-day read is a range on an index of `workflow_jobs.completed_at`, and its two lookups are on indexes of `runners.github_runner_id` and `workload_placements.runner_id`.
  **Source:** `migrations/0050_fleet_health.sql:37`
  **Verbatim excerpt:**
  > ```
  > CREATE INDEX workflow_jobs_completed_idx ON workflow_jobs (completed_at);
  > ```

- **Fact:** (the second index of the previous fact)
  **Source:** `migrations/0013_runner_identity_scope.sql:3`
  **Verbatim excerpt:**
  > ```
  > CREATE INDEX `runners_github_id_idx` ON `runners` (`github_runner_id`);
  > ```

- **Fact:** (the third index of the same fact)
  **Source:** `migrations/0022_fleet_foundation.sql:269`
  **Verbatim excerpt:**
  > ```
  > CREATE INDEX workload_placements_runner_idx ON workload_placements(runner_id);
  > ```

- **Fact:** the scan's schedule row (`cacheGateScanNextAt`) goes into the existing `settings` table, whose `key` is its primary key (the `ON CONFLICT(key)` upsert's target).
  **Source:** `migrations/0001_initial.sql:165-169`
  **Verbatim excerpt:**
  > ```
  > CREATE TABLE `settings` (
  > 	`key` text PRIMARY KEY NOT NULL,
  > 	`value` text NOT NULL,
  > 	`updated_by` text,
  > 	`updated_at` integer NOT NULL,
  > ```
