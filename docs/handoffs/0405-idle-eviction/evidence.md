# Evidence: #405 idle eviction

Source facts in unchanged code that the change relies on (F, Phase 6).

- **Fact:** A runner is `online`, with `registered_at`, from when its placement is reported running, not from when it listens to GitHub.
  **Source:** `crates/gridops-reconciler/src/fleet.rs:857-860`
  **Verbatim excerpt:**
  >     if placement.state == "running" && runner_status.as_deref() == Some("starting") {
  >         let now = now_millis();
  >         sqlx::query(
  >             "UPDATE runners SET status='online',container_name=?,registered_at=?,last_heartbeat_at=?,updated_at=? WHERE id=? AND status='starting'",

- **Fact:** A runner records a repository only when its pool's scope is `repository`; an organization pool's runner has none.
  **Source:** `crates/gridops-reconciler/src/main.rs:2920-2928`
  **Verbatim excerpt:**
  >     let target_repository = if pool.scope == "repository" {
  >         Some(match run {
  >             Some(run) => per_run::repository(app, run).await?,
  >             None => next_runner_repository(&app.database, &pool.id, pool.queue_scale_factor)
  >                 .await?
  >                 .context("runner pool has no available repositories")?,
  >         })
  >     } else {
  >         None

- **Fact:** An organization pool serves every repository of its installation.
  **Source:** `crates/gridops-core/src/autoscaling.rs:867`
  **Verbatim excerpt:**
  >               (candidate.scope='organization' AND candidate.installation_id=repo.installation_id)

- **Fact:** The open jobs have a partial index of their own.
  **Source:** `migrations/0043_workflow_job_attempts.sql:31-32`
  **Verbatim excerpt:**
  > CREATE INDEX workflow_jobs_open_created_idx ON workflow_jobs (created_at, id)
  >   WHERE status<>'completed';

- **Fact:** A runner's row becomes busy when the job's `in_progress` event is processed.
  **Source:** `crates/gridops-core/src/db.rs:232-234`
  **Verbatim excerpt:**
  >                 r#"UPDATE runners SET busy=1,status='busy',current_job_id=?,last_job_id=?,
  >                    github_runner_id=COALESCE(github_runner_id,?),
  >                    last_heartbeat_at=?,updated_at=? WHERE name=? AND deleted_at IS NULL"#,

- **Fact:** A removal is refused only for GitHub's answer that the runner is running a job; any other error does not stop `delete_runner`.
  **Source:** `crates/gridops-core/src/github.rs:158-163`
  **Verbatim excerpt:**
  >             Some((StatusCode::UNPROCESSABLE_ENTITY, details))
  >                 if details.contains("running a job") =>
  >             {
  >                 Ok(false)
  >             }
  >             Some((status, details)) => delete_failed(status, &details),

- **Fact:** After such an error `delete_runner` logs and goes on.
  **Source:** `crates/gridops-reconciler/src/main.rs:3536-3538`
  **Verbatim excerpt:**
  >                     Err(error) => {
  >                         tracing::warn!(runner_id = %runner.id, error = ?error, "could not remove GitHub runner registration");
  >                     }

- **Fact:** The pass interval is an hour at most.
  **Source:** `crates/gridops-reconciler/src/main.rs:555-557`
  **Verbatim excerpt:**
  >         let interval = setting_i64(&reconciler.database, "reconcileIntervalSeconds", 30)
  >             .await
  >             .clamp(5, 3_600);

- **Fact:** A GitLab runner without a job ends by itself, after 600 seconds unless its pool sets another time.
  **Source:** `crates/gridops-core/src/provisioning.rs:8-9`
  **Verbatim excerpt:**
  > /// The `--wait-timeout` a GitLab runner gets when its pool sets none (#139).
  > pub const GITLAB_DEFAULT_WAIT_TIMEOUT_SECS: u32 = 600;

## Appended by T (Phase 7): facts the tests rely on

- **Fact:** A pass updates a built-in runner's `updated_at` only when its status changes, so time passed in a test stays passed.
  **Source:** `crates/gridops-reconciler/src/main.rs:1011`
  **Verbatim excerpt:**
  >                 "UPDATE runners SET status=?,last_heartbeat_at=?,updated_at=CASE WHEN status<>? THEN ? ELSE updated_at END WHERE id=?",

- **Fact:** A pool's runners are looked at newest first, which the smaller-pool test uses.
  **Source:** `crates/gridops-reconciler/src/main.rs:3768`
  **Verbatim excerpt:**
  >            WHERE runner.pool_id=? AND runner.deleted_at IS NULL ORDER BY runner.created_at DESC"#,

- **Fact:** A runner for rebalancing must have been connected for two minutes.
  **Source:** `crates/gridops-reconciler/src/per_run.rs:26`
  **Verbatim excerpt:**
  > const GRACE_MILLIS: i64 = 2 * 60_000;

- **Fact:** `runners.id` is a text primary key, so a lookup by id shows as `sqlite_autoindex_runners_1` in a query plan.
  **Source:** `migrations/0047_gitlab.sql:122-123`
  **Verbatim excerpt:**
  > CREATE TABLE `runners_new` (
  > 	`id` text PRIMARY KEY NOT NULL,

- **Fact:** The index through which a pool's runners are read.
  **Source:** `migrations/0047_gitlab.sql:161`
  **Verbatim excerpt:**
  > CREATE INDEX `runners_pool_status_idx` ON `runners` (`pool_id`,`status`);

- **Fact:** The index through which a run's jobs are read.
  **Source:** `migrations/0001_initial.sql:238`
  **Verbatim excerpt:**
  > CREATE INDEX `workflow_jobs_run_status_idx` ON `workflow_jobs` (`run_id`,`status`);--> statement-breakpoint
