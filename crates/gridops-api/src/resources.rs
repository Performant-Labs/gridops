use std::{
    collections::{HashMap, HashSet},
    io::SeekFrom,
    path::{Path as FilePath, PathBuf},
    time::Duration,
};

use axum::{
    Json,
    body::Body,
    extract::{Path, Query, State},
    http::{Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use chrono::{SecondsFormat, Utc};
use futures_util::{StreamExt as _, TryStreamExt as _, stream};
use gridops_core::{
    ConfigurationState, CreateRunnerPool, GitHubRepository, GitHubWorkflowJob, GitHubWorkflowStep,
    JitRequest, PerRunModes, RepositoryCapacity, RepositoryPage, RunnerTarget, UpdateRunnerPool,
    build_info, compatible_runner_provider, effective_runner_labels,
    fleet::{registry::snapshot_retention, targets::per_run_modes},
    job_log::{LogAnnotation, StructuredLogStep, structure_job_log},
    next_runner_provider, next_runner_repository, now_millis,
    provisioning::{
        Deregistered, UnwantedRegistration, deleted_meanwhile, deregister_idle, may_have_a_job,
        remove_registration, remove_registration_now, still_wanted,
    },
    retention, validate_per_run_mode, validate_pool_choice,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use sqlx::{FromRow, Row as _};
use tokio::io::{AsyncReadExt as _, AsyncSeekExt as _, AsyncWriteExt as _};

use crate::{
    access::{OptionalPoolUser, PoolUser, PoolWriteUser, PoolsManage, PoolsRead},
    auth::{
        AuthUser, OptionalAuth, assert_installation_admin, assert_pool_admin, audit,
        require_system_admin,
    },
    error::{ApiError, ApiResult},
    oauth::{control_token, upsert_repository, user_access_token},
    state::AppState,
    webhooks::SWEEP_GRACE_MILLIS,
};

mod route_security;
pub(crate) use self::route_security::SameOrigin;

const MAX_ARCHIVED_LOG_BYTES: i64 = 100 * 1_024 * 1_024;
const MAX_ARCHIVED_LOG_VIEW_BYTES: u64 = 1_000_000;
const MAX_STRUCTURED_LOG_BYTES: usize = 25 * 1_024 * 1_024;
const DEFAULT_PAGE_SIZE: i64 = 25;
/// Overview success rate window, reported to clients as `successRateWindowDays`.
const SUCCESS_RATE_WINDOW_DAYS: i64 = 7;
const FALLBACK_MANAGER_CPU_LIMIT: i64 = 2;
const FALLBACK_MANAGER_MEMORY_LIMIT_MB: i64 = 2_048;

/// The status a run `wr` is shown with. GitHub keeps a run queued until none of
/// its jobs is waiting for a runner, even while others run, so a run with a
/// running job shows as in progress.
macro_rules! run_status {
    () => {
        "CASE WHEN wr.status<>'completed' AND EXISTS (SELECT 1 FROM workflow_jobs running
          WHERE running.run_id=wr.id AND running.status='in_progress') THEN 'in_progress' ELSE wr.status END"
    };
}

/// How many jobs of an unfinished run `wr` haven't started yet.
macro_rules! waiting_jobs {
    () => {
        "CASE WHEN wr.status='completed' THEN 0 ELSE (SELECT COUNT(*) FROM workflow_jobs waiting
          WHERE waiting.run_id=wr.id AND waiting.status IN ('queued','waiting','pending','requested')) END"
    };
}

/// The queued jobs the signed-in user can see, as a `FROM ... WHERE` clause
/// over `wj` (the job), `wr` (its run) and `repo`; binds the user id. A job of
/// a finished run doesn't count: GitHub can leave one listed as queued after
/// its run completes, and it never runs. Jobs GitHub lists as `waiting`,
/// `pending` or `requested` count with `queued` ones, as the run list counts a
/// run's waiting jobs. The Overview's queued count, its split into waiting and
/// unmatched, and its list of queued jobs are all built on this, so they can't
/// disagree.
macro_rules! visible_queued_jobs {
    () => {
        "FROM workflow_jobs wj
          JOIN workflow_runs wr ON wr.id=wj.run_id
          JOIN repositories repo ON repo.id=wr.repository_id
          JOIN user_installations visible ON visible.installation_id=repo.installation_id
          WHERE visible.user_id=? AND wj.status IN ('queued','waiting','pending','requested') AND wr.status!='completed'"
    };
}

/// Every queued job of the fleet, whoever can see it: the clause of
/// `visible_queued_jobs!` without its user (#197, the fleet health page).
/// `wj.status<>'completed'` changes no result (the `IN` list already
/// excludes it); it is there so SQLite reads the jobs through the partial
/// `workflow_jobs_open_created_idx` (`WHERE status<>'completed'`), which
/// holds only the open jobs, instead of scanning every job ever recorded:
/// fleet health's live read runs this on every computation (#245).
macro_rules! fleet_queued_jobs {
    () => {
        "FROM workflow_jobs wj
          JOIN workflow_runs wr ON wr.id=wj.run_id
          JOIN repositories repo ON repo.id=wr.repository_id
          WHERE wj.status<>'completed' AND wj.status IN ('queued','waiting','pending','requested')
            AND wr.status!='completed'"
    };
}

mod gitlab;
#[cfg(test)]
mod gitlab_tests;
mod overview_queue;
mod pool_deletion;
pub(crate) use pool_deletion::PoolDeletions;
pub use pool_deletion::delete_runner_pool;
// #201's `collect_live` reads it (D-3(b)).
#[cfg_attr(not(test), allow(unused_imports))]
pub(crate) use self::overview_queue::{PoolWaits, fleet_queue_breakdown};
// #197 (D-3(b)): the fleet-wide queue breakdown #201 reads.
#[cfg(test)]
mod fleet_queue_tests;
#[cfg(test)]
mod pool_query_tests;
mod tart_host;
pub(crate) use self::gitlab::credentials as gitlab_credentials;
pub use self::gitlab::{
    create_gitlab_connection, delete_gitlab_connection, gitlab_connections,
    rotate_gitlab_webhook_secret, update_gitlab_connection, verify_gitlab_connection,
};
pub use self::tart_host::tart_host;

#[derive(Debug, FromRow)]
struct PoolAccess {
    installation_id: i64,
    installation_permission: String,
    account_login: String,
    repository_id: Option<i64>,
    repository_owner: Option<String>,
    repository_name: Option<String>,
    name: String,
    scope: String,
    mode: String,
    provider: String,
    providers: String,
    labels: String,
    image: String,
    docker_image: String,
    tart_image: String,
    macos_runtime: String,
    desired_count: i64,
    min_count: i64,
    max_count: i64,
    cpu_limit: f64,
    memory_limit_mb: i64,
    runner_group_id: i64,
    run_untagged: bool,
    choose_first: bool,
    choose_last: bool,
    per_run_runners: bool,
    ephemeral: bool,
    paused: bool,
    state: String,
    autoscaling_enabled: bool,
    exclusive_labels: bool,
    queue_scale_factor: i64,
    idle_timeout_minutes: i64,
    configuration_version: i64,
    provision_failure_count: i64,
    provision_retry_at: Option<i64>,
    provision_circuit_open: bool,
    provision_wait_reason: Option<String>,
}

#[derive(Debug, FromRow)]
struct RunnerAccess {
    runner_id: String,
    runner_name: String,
    container_id: Option<String>,
    github_runner_id: Option<i64>,
    ci_platform: String,
    bitbucket_connection_id: Option<String>,
    bitbucket_runner_uuid: Option<String>,
    gitlab_connection_id: Option<String>,
    gitlab_runner_id: Option<i64>,
    provider: String,
    runner_status: String,
    busy: bool,
    ephemeral: bool,
    configuration_version: i64,
    last_job_id: Option<i64>,
    pool_id: String,
    pool_name: String,
    installation_id: i64,
    account_login: String,
    target_repository_id: Option<i64>,
    /// Registered for one workflow run (#409). The reconciler removes it when
    /// its run needs it no more, and knows when that is safe, so nothing here
    /// removes it but an operator who asks for it.
    for_a_run: bool,
    repository_owner: Option<String>,
    repository_name: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct PoolAction {
    action: String,
    #[serde(rename = "desiredCount")]
    desired_count: Option<i64>,
}

#[derive(Deserialize)]
pub(crate) struct RunnerAction {
    action: String,
}

#[derive(Deserialize)]
pub(crate) struct WorkflowAction {
    action: String,
}

#[derive(Deserialize)]
pub(crate) struct SearchQuery {
    q: String,
}

#[derive(Deserialize)]
pub(crate) struct RepositoryQuery {
    q: Option<String>,
    page: Option<i64>,
    #[serde(rename = "perPage")]
    per_page: Option<i64>,
}

#[derive(Deserialize)]
pub(crate) struct PaginationQuery {
    pub(crate) page: Option<i64>,
    #[serde(rename = "perPage")]
    pub(crate) per_page: Option<i64>,
}

#[derive(Deserialize)]
pub(crate) struct RunnersQuery {
    page: Option<i64>,
    #[serde(rename = "perPage")]
    per_page: Option<i64>,
    pool: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct LogTargetsQuery {
    page: Option<i64>,
    #[serde(rename = "perPage")]
    per_page: Option<i64>,
    target: Option<String>,
}

#[derive(Clone)]
struct InstallationAccess {
    id: i64,
    account_login: String,
    account_type: String,
    repository_selection: String,
}

struct AvailableRepository {
    installation: InstallationAccess,
    repository: GitHubRepository,
}

struct RepositoryStats {
    last_synced_at: i64,
    pool_count: i64,
    run_count: i64,
    last_run_at: Option<i64>,
}

#[derive(FromRow)]
struct BitbucketPoolConnection {
    id: String,
    workspace: String,
    workspace_uuid: String,
    access_token_key: String,
}

#[derive(Deserialize)]
pub(crate) struct CapacityQuery {
    window: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct LogStreamQuery {
    tail: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemSettings {
    log_retention_days: i64,
    log_storage_budget_mb: i64,
    webhook_retention_days: i64,
    audit_retention_days: i64,
    reconcile_interval_seconds: i64,
    github_sync_interval_seconds: i64,
    auto_update_images: bool,
    provisioning_paused: bool,
    /// The Tart host's macOS VM slots. Left out, it stays as it is.
    #[serde(default)]
    macos_vm_slots: Option<i64>,
    /// Days of fleet inventory snapshots kept. Left out, it stays as it is.
    #[serde(default)]
    inventory_snapshot_retention_days: Option<i64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateBitbucketConnection {
    name: String,
    workspace: String,
    access_token: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateBitbucketConnection {
    name: String,
    /// A replacement token; blank or missing keeps the current one.
    #[serde(default)]
    access_token: Option<String>,
}

pub async fn health(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    sqlx::query("SELECT 1").execute(&state.database).await?;
    Ok(Json(json!({
        "status": "ok",
        "service": "gridops-api",
        "database": "sqlite",
        "version": build_info::VERSION,
        "buildNumber": build_info::build_number(),
        "commit": build_info::commit(),
        "time": Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true),
    })))
}

/// The Overview's runner counts and run success numbers.
const OVERVIEW_RUNNER_METRICS: &str = r#"SELECT
          COUNT(DISTINCT r.id) AS runners,
          COUNT(DISTINCT CASE WHEN r.status IN ('idle','busy','online') THEN r.id END) AS online,
          -- Every runner that is not deleted is in exactly one of the next four.
          COUNT(DISTINCT CASE WHEN (r.status='busy' OR (r.status IN ('idle','online') AND r.busy=1)) THEN r.id END) AS busy,
          COUNT(DISTINCT CASE WHEN r.status IN ('idle','online') AND r.busy=0 THEN r.id END) AS idle,
          COUNT(DISTINCT CASE WHEN r.status='starting' THEN r.id END) AS starting,
          COUNT(DISTINCT CASE WHEN r.status NOT IN ('busy','idle','online','starting') THEN r.id END) AS unavailable,
          (SELECT COUNT(*) FROM workflow_runs wr JOIN repositories repo ON repo.id=wr.repository_id
            JOIN user_installations ui3 ON ui3.installation_id=repo.installation_id
            WHERE ui3.user_id=? AND wr.completed_at>=?
              AND wr.conclusion IN ('success','failure','startup_failure','timed_out')) AS counted_runs,
          (SELECT COUNT(*) FROM workflow_runs wr JOIN repositories repo ON repo.id=wr.repository_id
            JOIN user_installations ui4 ON ui4.installation_id=repo.installation_id
            WHERE ui4.user_id=? AND wr.conclusion='success'
              AND wr.completed_at>=?) AS successful_runs
        FROM runner_pools p
        LEFT JOIN runners r ON r.pool_id=p.id AND r.deleted_at IS NULL
        WHERE EXISTS (SELECT 1 FROM runner_pool_installations mapped WHERE mapped.pool_id=p.id)
          AND NOT EXISTS (
            SELECT 1 FROM runner_pool_installations mapped WHERE mapped.pool_id=p.id
              AND NOT EXISTS (SELECT 1 FROM user_installations access
                WHERE access.user_id=? AND access.installation_id=mapped.installation_id)
          )"#;

/// The Overview's newest pools, with their runner counts.
const OVERVIEW_POOLS: &str = r#"SELECT p.id,p.name,p.scope,p.desired_count,p.mode,p.state,p.paused,
          COUNT(CASE WHEN r.status IN ('idle','busy','online') THEN 1 END) AS online,
          COUNT(CASE WHEN r.busy=1 THEN 1 END) AS busy
        FROM runner_pools p LEFT JOIN runners r ON r.pool_id=p.id AND r.deleted_at IS NULL
        WHERE EXISTS (SELECT 1 FROM runner_pool_installations mapped WHERE mapped.pool_id=p.id)
          AND NOT EXISTS (
            SELECT 1 FROM runner_pool_installations mapped WHERE mapped.pool_id=p.id
              AND NOT EXISTS (SELECT 1 FROM user_installations access
                WHERE access.user_id=? AND access.installation_id=mapped.installation_id)
          )
        GROUP BY p.id ORDER BY p.created_at DESC LIMIT 8"#;

pub async fn overview(
    State(state): State<AppState>,
    OptionalAuth(user): OptionalAuth,
) -> ApiResult<Json<Value>> {
    let configuration = configuration(&state).await?;
    let Some(user) = user else {
        return Ok(Json(json!({
            "authenticated": false,
            "configuration": configuration,
            "metrics": {
              "runners": 0, "online": 0, "busy": 0, "idle": 0, "starting": 0, "unavailable": 0,
              "queuedJobs": 0, "queuedWaiting": 0, "queuedManual": 0, "queuedUnmatched": 0,
              "successRate": null,
              "successRateWindowDays": SUCCESS_RATE_WINDOW_DAYS, "successRateRuns": 0,
            },
            "queue": { "unmatched": 0, "otherPools": 0, "missingLabels": [] },
            "slo": {
              "windowHours": 24,
              "queue": { "oldestSeconds": null, "p95Seconds": null },
              "startLatency": { "sampleSize": 0, "p50Seconds": null, "p95Seconds": null },
              "runnerStarts": null, "reconcilerPass": null,
              "failures": [], "alerts": [],
            },
            "machines": null,
            "pools": [], "runs": [], "activity": [], "installations": 0,
        })));
    };
    // Success rate is a current-health signal, not history: it covers runs
    // that completed in the last `SUCCESS_RATE_WINDOW_DAYS` days. Only
    // conclusions that say whether the work succeeded are counted:
    //   success                                  -> success
    //   failure, startup_failure, timed_out      -> failure
    //   skipped (never ran), cancelled (stopped by a person or superseded by
    //   a newer run), action_required, neutral, stale, and runs with no
    //   conclusion -> left out of both the numerator and the denominator.
    let metrics_window_start =
        now_millis().saturating_sub(SUCCESS_RATE_WINDOW_DAYS * 24 * 60 * 60 * 1_000);
    let metrics = sqlx::query(OVERVIEW_RUNNER_METRICS)
        .bind(&user.id)
        .bind(metrics_window_start)
        .bind(&user.id)
        .bind(metrics_window_start)
        .bind(&user.id)
        .fetch_one(&state.database)
        .await?;
    let counted_runs = metrics.get::<i64, _>("counted_runs");
    let success_rate = (counted_runs > 0).then(|| {
        ((metrics.get::<i64, _>("successful_runs") as f64 / counted_runs as f64) * 1_000.0).round()
            / 10.0
    });
    let now = now_millis();
    let queue = overview_queue::queue_breakdown(&state, &user, now).await?;
    let slo_rows = sqlx::query(
        r#"SELECT wj.id,wj.status,wr.status AS run_status,wj.conclusion,wj.created_at,wj.started_at
          FROM workflow_jobs wj
          JOIN workflow_runs wr ON wr.id=wj.run_id
          JOIN repositories repo ON repo.id=wr.repository_id
          JOIN user_installations ui ON ui.installation_id=repo.installation_id
          WHERE ui.user_id=? AND wj.created_at>=?"#,
    )
    .bind(&user.id)
    .bind(now.saturating_sub(24 * 60 * 60 * 1_000))
    .fetch_all(&state.database)
    .await?;
    let mut queue_ages = Vec::new();
    // The job the Oldest queued tile is about: its age and id.
    let mut oldest_queued: Option<(i64, i64)> = None;
    let mut start_latencies = Vec::new();
    let mut failure_reasons = HashMap::<String, i64>::new();
    for row in &slo_rows {
        let created_at = row.get::<i64, _>("created_at");
        // A job still listed as queued in a finished run never runs.
        if matches!(
            row.get::<String, _>("status").as_str(),
            "queued" | "waiting" | "pending" | "requested"
        ) && row.get::<String, _>("run_status") != "completed"
        {
            let age = now.saturating_sub(created_at);
            queue_ages.push(age);
            if oldest_queued.is_none_or(|(oldest, _)| age > oldest) {
                oldest_queued = Some((age, row.get::<i64, _>("id")));
            }
        }
        if let Some(started_at) = row.try_get::<Option<i64>, _>("started_at").ok().flatten()
            && started_at >= created_at
        {
            start_latencies.push(started_at.saturating_sub(created_at));
        }
        if let Some(conclusion) = row
            .try_get::<Option<String>, _>("conclusion")
            .ok()
            .flatten()
            && conclusion != "success"
            && conclusion != "skipped"
        {
            *failure_reasons.entry(conclusion).or_default() += 1;
        }
    }
    let oldest_queue_age_ms = oldest_queued.map(|(age, _)| age);
    let oldest_queued_job = match oldest_queued {
        Some((_, id)) => queued_job_reference(&state, id).await?,
        None => None,
    };
    let queue_p95_ms = percentile_millis(&queue_ages, 95);
    let start_p50_ms = percentile_millis(&start_latencies, 50);
    let start_p95_ms = percentile_millis(&start_latencies, 95);
    let window_start = now.saturating_sub(24 * 60 * 60 * 1_000);
    let runner_starts = runner_start_phases(&state, &user.id, window_start).await?;
    let reconciler_pass = reconciler_passes(&state, window_start).await?;
    let machines = machine_performance(
        &state,
        &user.id,
        now.saturating_sub(MACHINE_WINDOW_DAYS * 24 * 60 * 60 * 1_000),
    )
    .await?;
    let mut failures = failure_reasons.into_iter().collect::<Vec<_>>();
    failures.sort_by(|left, right| right.1.cmp(&left.1).then_with(|| left.0.cmp(&right.0)));
    failures.truncate(3);

    let provisioning = sqlx::query(
        r#"SELECT
          SUM(CASE WHEN p.provision_circuit_open=1 THEN 1 ELSE 0 END) AS open_circuits,
          SUM(p.provision_failure_count) AS failures
        FROM runner_pools p
        WHERE EXISTS (SELECT 1 FROM runner_pool_installations mapped WHERE mapped.pool_id=p.id)
          AND NOT EXISTS (
            SELECT 1 FROM runner_pool_installations mapped WHERE mapped.pool_id=p.id
              AND NOT EXISTS (SELECT 1 FROM user_installations access
                WHERE access.user_id=? AND access.installation_id=mapped.installation_id)
          )"#,
    )
    .bind(&user.id)
    .fetch_one(&state.database)
    .await?;
    let failed_webhooks = sqlx::query_scalar::<_, i64>(
        r#"SELECT COUNT(*) FROM webhook_deliveries wd
          WHERE wd.status='failed' AND wd.received_at>=?
            AND (wd.installation_id IS NULL OR EXISTS (SELECT 1 FROM user_installations ui
              WHERE ui.installation_id=wd.installation_id AND ui.user_id=?))"#,
    )
    .bind(now.saturating_sub(24 * 60 * 60 * 1_000))
    .bind(&user.id)
    .fetch_one(&state.database)
    .await?;
    // #342: signed deliveries the background processor has not taken past
    // the sweep's grace, which the sweep is (re)trying.
    let waiting_webhooks = sqlx::query_scalar::<_, i64>(
        r#"SELECT COUNT(*) FROM webhook_deliveries wd
          WHERE wd.status='received' AND wd.signature_valid=1 AND wd.received_at<?
            AND (wd.installation_id IS NULL OR EXISTS (SELECT 1 FROM user_installations ui
              WHERE ui.installation_id=wd.installation_id AND ui.user_id=?))"#,
    )
    .bind(now.saturating_sub(SWEEP_GRACE_MILLIS))
    .bind(&user.id)
    .fetch_one(&state.database)
    .await?;
    let mut alerts = Vec::new();
    // Jobs no pool can run are named by their own alerts; this one is for jobs
    // a pool serves that are waiting for it to have capacity.
    alerts.extend(queue.alerts());
    if let Some(age) = queue
        .oldest_waiting_millis
        .filter(|age| *age >= 5 * 60 * 1_000)
    {
        // Named, so it can be checked against GitHub (#34): the reconciler
        // asks GitHub about a job open this long, and `confirmedAt` says when
        // GitHub last reported it.
        let job = match queue.oldest_waiting_job {
            Some(id) => queued_job_reference(&state, id).await?,
            None => None,
        };
        let detail = match &job {
            Some(job) => format!(
                "{}: {} in {} ({}).",
                format_duration_millis(age),
                job["name"].as_str().unwrap_or_default(),
                job["repository"].as_str().unwrap_or_default(),
                job["workflow"].as_str().unwrap_or_default(),
            ),
            None => format_duration_millis(age),
        };
        alerts.push(json!({
            "level": "warning", "title": "Jobs have been waiting for over five minutes",
            "detail": detail,
            "href": "/queued-jobs",
            "job": job,
        }));
    }
    let open_circuits = provisioning.get::<i64, _>("open_circuits");
    if open_circuits > 0 {
        alerts.push(json!({
            "level": "error", "title": format!(
                "{open_circuits} provisioning {} open",
                if open_circuits == 1 { "circuit is" } else { "circuits are" }
            ),
            "detail": "GridOps is pausing repeated failed runner starts until the pool is retried.",
            "href": "/runner-pools",
        }));
    }
    if failed_webhooks > 0 {
        alerts.push(json!({
            "level": "warning", "title": format!(
                "{failed_webhooks} webhook {} failed in the last 24h",
                if failed_webhooks == 1 { "delivery" } else { "deliveries" }
            ),
            "detail": "Polling continues to synchronize Actions data, but delivery failures should be reviewed.",
            "href": "/webhooks",
        }));
    }
    if waiting_webhooks > 0 {
        alerts.push(json!({
            "level": "warning", "title": format!(
                "{waiting_webhooks} webhook {} waiting to be processed",
                if waiting_webhooks == 1 { "delivery is" } else { "deliveries are" }
            ),
            "detail": "They were received over a minute ago. The webhook sweep processes them, oldest first.",
            "href": "/webhooks",
        }));
    }
    alerts.extend(disk_alerts(&state, &user.role, now).await);
    alerts.extend(start_gate_alerts(&state, &user.role, now).await);

    let pool_rows = sqlx::query(OVERVIEW_POOLS)
        .bind(&user.id)
        .fetch_all(&state.database)
        .await?;
    let pools = pool_rows
        .iter()
        .map(|row| {
            json!({
                "id": row.get::<String, _>("id"), "name": row.get::<String, _>("name"),
                "scope": row.get::<String, _>("scope"), "desired": row.get::<i64, _>("desired_count"),
                "online": row.get::<i64, _>("online"), "busy": row.get::<i64, _>("busy"),
                // Only the jobs under this pool (autoscaling or manual), so
                // rows never share a job.
                "queue": queue.by_pool.get(&row.get::<String, _>("id")).copied().unwrap_or_default(),
                "mode": row.get::<String, _>("mode"),
                "status": if row.get::<bool, _>("paused") { "paused".into() } else { row.get::<String, _>("state") },
            })
        })
        .collect::<Vec<_>>();
    let listed_pools = pool_rows
        .iter()
        .map(|row| row.get::<String, _>("id"))
        .collect::<Vec<_>>();
    let run_rows = sqlx::query(concat!(
        "SELECT wr.id,repo.full_name,wr.workflow_name,wr.head_branch,",
        run_status!(),
        " AS status,",
        waiting_jobs!(),
        r#" AS waiting_jobs,wr.conclusion,
          wr.started_at,wr.completed_at,wr.html_url FROM workflow_runs wr
        JOIN repositories repo ON repo.id=wr.repository_id
        JOIN user_installations ui ON ui.installation_id=repo.installation_id
        WHERE ui.user_id=? ORDER BY wr.github_created_at DESC LIMIT 6"#,
    ))
    .bind(&user.id)
    .fetch_all(&state.database)
    .await?;
    let runs = run_rows
        .iter()
        .map(|row| {
            json!({
                "id": row.get::<i64, _>("id"), "repository": row.get::<String, _>("full_name"),
                "workflow": row.get::<String, _>("workflow_name"), "branch": row.try_get::<Option<String>, _>("head_branch").ok().flatten(),
                "status": row.get::<String, _>("status"), "conclusion": row.try_get::<Option<String>, _>("conclusion").ok().flatten(),
                "waitingJobs": row.get::<i64, _>("waiting_jobs"),
                "startedAt": iso_optional(row.try_get::<Option<i64>, _>("started_at").ok().flatten()),
                "completedAt": iso_optional(row.try_get::<Option<i64>, _>("completed_at").ok().flatten()),
                "htmlUrl": row.get::<String, _>("html_url"),
            })
        })
        .collect::<Vec<_>>();
    let activity_rows = sqlx::query(
        r#"SELECT re.id,re.level,re.event,re.message,re.runner_id,re.pool_id,re.created_at FROM runner_events re
        WHERE EXISTS (
          SELECT 1 FROM runner_pools p WHERE p.id=re.pool_id
            AND EXISTS (SELECT 1 FROM runner_pool_installations mapped WHERE mapped.pool_id=p.id)
            AND NOT EXISTS (
              SELECT 1 FROM runner_pool_installations mapped WHERE mapped.pool_id=p.id
                AND NOT EXISTS (SELECT 1 FROM user_installations access
                  WHERE access.user_id=? AND access.installation_id=mapped.installation_id)
            )
        )
        ORDER BY re.created_at DESC LIMIT 8"#,
    )
    .bind(&user.id)
    .fetch_all(&state.database)
    .await?;
    let activity = activity_rows
        .iter()
        .map(|row| {
            json!({
                "id": row.get::<String, _>("id"), "level": row.get::<String, _>("level"),
                "event": row.get::<String, _>("event"), "message": row.get::<String, _>("message"),
                "runnerId": row.try_get::<Option<String>, _>("runner_id").ok().flatten(),
                "poolId": row.try_get::<Option<String>, _>("pool_id").ok().flatten(),
                "createdAt": iso(row.get::<i64, _>("created_at")),
            })
        })
        .collect::<Vec<_>>();
    let installations = sqlx::query(
        "SELECT COUNT(*) AS count FROM user_installations ui JOIN installations i ON i.id=ui.installation_id WHERE ui.user_id=? AND i.suspended_at IS NULL",
    )
    .bind(&user.id)
    .fetch_one(&state.database)
    .await?
    .get::<i64, _>("count");
    Ok(Json(json!({
        "authenticated": true,
        "configuration": configuration,
        "metrics": {
            "runners": metrics.get::<i64, _>("runners"), "online": metrics.get::<i64, _>("online"),
            "busy": metrics.get::<i64, _>("busy"), "idle": metrics.get::<i64, _>("idle"),
            "starting": metrics.get::<i64, _>("starting"),
            "unavailable": metrics.get::<i64, _>("unavailable"),
            "queuedJobs": queue.total(), "queuedWaiting": queue.waiting,
            "queuedManual": queue.manual, "queuedUnmatched": queue.unmatched,
            "successRate": success_rate,
            "successRateWindowDays": SUCCESS_RATE_WINDOW_DAYS,
            "successRateRuns": counted_runs,
        },
        // The pool rows' `queue` plus `otherPools` plus `unmatched` is the Queued tile.
        "queue": {
            "unmatched": queue.unmatched,
            "otherPools": queue.served_outside(&listed_pools),
            "missingLabels": queue.missing_labels_json(),
        },
        "slo": {
            "windowHours": 24,
            "queue": {
                "oldestSeconds": oldest_queue_age_ms.map(millis_to_seconds),
                "oldestJob": oldest_queued_job,
                "p95Seconds": queue_p95_ms.map(millis_to_seconds),
            },
            "startLatency": {
                "sampleSize": start_latencies.len(),
                "p50Seconds": start_p50_ms.map(millis_to_seconds),
                "p95Seconds": start_p95_ms.map(millis_to_seconds),
            },
            "runnerStarts": runner_starts,
            "reconcilerPass": reconciler_pass,
            "failures": failures.into_iter().map(|(reason, count)| json!({ "reason": reason, "count": count })).collect::<Vec<_>>(),
            "alerts": alerts,
        },
        "machines": machines,
        "pools": pools, "runs": runs, "activity": activity, "installations": installations,
    })))
}

/// A queued job as the Overview names it: which job, where, and when GitHub
/// last reported its status (`confirmedAt`, null for a row from before that
/// was recorded). `id` must come from a query scoped to the viewer.
async fn queued_job_reference(state: &AppState, id: i64) -> ApiResult<Option<Value>> {
    let row = sqlx::query(
        r#"SELECT wj.id,wj.name,wj.status,wj.html_url,wj.created_at,sync.confirmed_at,
          wr.workflow_name,repo.full_name
        FROM workflow_jobs wj
        JOIN workflow_runs wr ON wr.id=wj.run_id
        JOIN repositories repo ON repo.id=wr.repository_id
        LEFT JOIN workflow_job_sync sync ON sync.job_id=wj.id
        WHERE wj.id=?"#,
    )
    .bind(id)
    .fetch_optional(&state.database)
    .await?;
    Ok(row.map(|row| {
        json!({
            "id": row.get::<i64, _>("id"),
            "name": row.get::<String, _>("name"),
            "repository": row.get::<String, _>("full_name"),
            "workflow": row.get::<String, _>("workflow_name"),
            "htmlUrl": row.get::<String, _>("html_url"),
            "status": row.get::<String, _>("status"),
            "queuedAt": iso(row.get::<i64, _>("created_at")),
            "confirmedAt": iso_optional(row.get::<Option<i64>, _>("confirmed_at")),
        })
    }))
}

/// One page of the jobs counted as queued in the Overview, the ones that have
/// waited longest first, each with the pool it is under (the one the scaler
/// counts it for, or the manual-mode pool that can run it). Scoped to the
/// signed-in user's installations, as the count is. A job no pool serves
/// lists the labels it asked for that no pool the viewer can see offers
/// (`missingLabels`), as the Overview's alerts do; for every other job that
/// list is empty.
pub async fn queued_jobs(
    State(state): State<AppState>,
    Query(query): Query<PaginationQuery>,
    OptionalAuth(user): OptionalAuth,
) -> ApiResult<Json<Value>> {
    let (requested_page, per_page) = pagination(query.page, query.per_page);
    let Some(user) = user else {
        return Ok(empty_paginated_page(requested_page, per_page));
    };
    let total = sqlx::query_scalar::<_, i64>(concat!("SELECT COUNT(*) ", visible_queued_jobs!()))
        .bind(&user.id)
        .fetch_one(&state.database)
        .await?;
    let (page, offset) = bounded_pagination(requested_page, total, per_page);
    let rows = sqlx::query(concat!(
        "SELECT wj.id,wj.name,wj.labels,wj.html_url,wj.created_at,wr.id AS run_id,wr.workflow_name,
          wr.html_url AS run_url,repo.full_name ",
        visible_queued_jobs!(),
        " ORDER BY wj.created_at,wj.id LIMIT ? OFFSET ?"
    ))
    .bind(&user.id)
    .bind(per_page)
    .bind(offset)
    .fetch_all(&state.database)
    .await?;
    let now = now_millis();
    let (owners, pools, offered) = if rows.is_empty() {
        (
            HashMap::new(),
            HashMap::new(),
            overview_queue::OfferedLabels::default(),
        )
    } else {
        // The same ownership the scaler counts a pool's queue by, and the
        // Overview and a run's page show.
        let owners = gridops_core::waiting_job_pools(&state.database)
            .await?
            .into_iter()
            .filter_map(|job| job.owner)
            .map(|owner| (owner.job_id(), owner))
            .collect::<HashMap<_, _>>();
        let page_pools = rows
            .iter()
            .filter_map(|row| owners.get(&row.get::<i64, _>("id")))
            .map(|owner| owner.pool_id().to_owned())
            .collect::<Vec<_>>();
        let pools = queued_job_pools(&state, &user.id, &page_pools).await?;
        let offered = overview_queue::OfferedLabels::new(
            &overview_queue::visible_pools(&state, &user.id).await?,
        );
        (owners, pools, offered)
    };
    let items = rows
        .iter()
        .map(|row| {
            let id = row.get::<i64, _>("id");
            let owner = owners.get(&id);
            let pool = owner.and_then(|owner| pools.get(owner.pool_id()));
            let created_at = row.get::<i64, _>("created_at");
            let labels = json_array(row.get::<&str, _>("labels"));
            let missing_labels = if owner.is_none() {
                offered.missing(
                    &gridops_core::per_run::requested_labels(&labels, row.get("run_id"))
                        .pool_labels,
                )
            } else {
                Vec::new()
            };
            json!({
                "id": id, "name": row.get::<String, _>("name"),
                "repository": row.get::<String, _>("full_name"),
                "workflow": row.get::<String, _>("workflow_name"),
                "runId": row.get::<i64, _>("run_id"),
                "runUrl": row.get::<String, _>("run_url"),
                "htmlUrl": row.get::<String, _>("html_url"),
                "labels": labels,
                "missingLabels": missing_labels,
                "matchedPool": pool.map(|pool| json!({ "id": pool.id, "name": pool.name })),
                "waitingReason": queued_job_waiting_reason(owner, pool),
                "queuedAt": iso(created_at),
                "ageSeconds": millis_to_seconds(now.saturating_sub(created_at)),
            })
        })
        .collect::<Vec<_>>();
    Ok(paginated_page(&items, total, page, per_page))
}

/// What an owning pool says about the jobs it owns.
struct QueuedJobPool {
    id: String,
    name: String,
    /// Runners the pool is starting right now.
    starting_runners: i64,
}

/// The pools in `ids` the user may see, by id. A pool spanning installations
/// the user can't access is left out, as the Overview leaves it out.
async fn queued_job_pools(
    state: &AppState,
    user_id: &str,
    ids: &[String],
) -> ApiResult<HashMap<String, QueuedJobPool>> {
    let rows = sqlx::query(
        r#"SELECT p.id,p.name,
          (SELECT COUNT(*) FROM runners r WHERE r.pool_id=p.id AND r.deleted_at IS NULL
            AND r.status='starting') AS starting_runners
        FROM runner_pools p
        WHERE p.id IN (SELECT value FROM json_each(?))
          AND EXISTS (SELECT 1 FROM runner_pool_installations mapped WHERE mapped.pool_id=p.id)
          AND NOT EXISTS (
            SELECT 1 FROM runner_pool_installations mapped WHERE mapped.pool_id=p.id
              AND NOT EXISTS (SELECT 1 FROM user_installations access
                WHERE access.user_id=? AND access.installation_id=mapped.installation_id)
          )"#,
    )
    .bind(serde_json::to_string(ids).unwrap_or_else(|_| "[]".into()))
    .bind(user_id)
    .fetch_all(&state.database)
    .await?;
    Ok(rows
        .iter()
        .map(|row| {
            let pool = QueuedJobPool {
                id: row.get("id"),
                name: row.get("name"),
                starting_runners: row.get("starting_runners"),
            };
            (pool.id.clone(), pool)
        })
        .collect())
}

/// Why a queued job is still waiting, from what the scaler and the pool's
/// runners say. Only reasons the data shows are given:
///
/// - `no_matching_pool`: no pool serving the job's repository that can run
///   its labels will run it: there is none, or each is paused or has an open
///   provisioning circuit. Its `missingLabels` say which labels no pool
///   offers at all; when that is empty, pools offering them exist but are
///   paused, tripped or don't offer them all together.
/// - `pool_not_visible`: its pool also covers installations the viewer can't
///   see, so the pool isn't named.
/// - `manual_pool`: only a manual-mode pool can run it. Nothing starts a
///   runner for it; it runs when one of that pool's own runners is free.
/// - `pool_at_capacity`: every pool that could run it had used up its room
///   (`max_count` less busy runners) before this job's turn.
/// - `runner_starting`: its pool is starting a runner.
/// - `waiting_for_runner`: its pool has room and nothing starting, so the
///   job waits for the next scaling pass or an idle runner.
fn queued_job_waiting_reason(
    owner: Option<&gridops_core::WaitingJobOwner>,
    pool: Option<&QueuedJobPool>,
) -> &'static str {
    use gridops_core::WaitingJobOwner::{Manual, Scaling};
    match (owner, pool) {
        (None, _) => "no_matching_pool",
        (Some(_), None) => "pool_not_visible",
        (Some(Manual { .. }), _) => "manual_pool",
        (Some(Scaling(owner)), _) if owner.over_capacity => "pool_at_capacity",
        (Some(_), Some(pool)) if pool.starting_runners > 0 => "runner_starting",
        _ => "waiting_for_runner",
    }
}

pub async fn capacity_history(
    State(state): State<AppState>,
    Query(query): Query<CapacityQuery>,
    OptionalPoolUser(user, ..): OptionalPoolUser<PoolsRead>,
) -> ApiResult<Json<Value>> {
    let window = query.window.as_deref().unwrap_or("24h");
    let (window_millis, bucket_millis) = capacity_window(window)
        .ok_or_else(|| ApiError::BadRequest("Capacity window must be 24h, 7d, or 30d.".into()))?;
    let Some(user) = user else {
        return Ok(Json(json!({ "window": window, "points": [] })));
    };
    let cutoff = now_millis().saturating_sub(window_millis);
    let rows = sqlx::query(
        r#"SELECT bucket,SUM(available) AS available,SUM(busy) AS busy,SUM(queued) AS queued
          FROM (
            SELECT cs.pool_id,(cs.recorded_at / ?) * ? AS bucket,
              CAST(ROUND(AVG(cs.available)) AS INTEGER) AS available,
              CAST(ROUND(AVG(cs.busy)) AS INTEGER) AS busy,
              CAST(ROUND(AVG(cs.queued)) AS INTEGER) AS queued
            FROM capacity_samples cs JOIN runner_pools p ON p.id=cs.pool_id
            WHERE cs.recorded_at>=?
              AND EXISTS (SELECT 1 FROM runner_pool_installations mapped WHERE mapped.pool_id=p.id)
              AND NOT EXISTS (
                SELECT 1 FROM runner_pool_installations mapped WHERE mapped.pool_id=p.id
                  AND NOT EXISTS (SELECT 1 FROM user_installations access
                    WHERE access.user_id=? AND access.installation_id=mapped.installation_id)
              )
            GROUP BY cs.pool_id,bucket
          ) samples GROUP BY bucket ORDER BY bucket"#,
    )
    .bind(bucket_millis)
    .bind(bucket_millis)
    .bind(cutoff)
    .bind(&user.id)
    .fetch_all(&state.database)
    .await?;
    let points = rows
        .iter()
        .map(|row| {
            json!({
                "recordedAt": iso(row.get::<i64, _>("bucket")),
                "available": row.get::<i64, _>("available"),
                "busy": row.get::<i64, _>("busy"),
                "queued": row.get::<i64, _>("queued"),
            })
        })
        .collect::<Vec<_>>();
    Ok(Json(json!({ "window": window, "points": points })))
}

pub async fn repositories(
    State(state): State<AppState>,
    Query(query): Query<RepositoryQuery>,
    OptionalAuth(user): OptionalAuth,
) -> ApiResult<Json<Value>> {
    let requested_page = query_page(query.page);
    let per_page = query.per_page.unwrap_or(50).clamp(1, 100);
    let query = query.q.unwrap_or_default().trim().to_owned();
    if query.len() > 100 {
        return Err(ApiError::BadRequest(
            "Repository search is limited to 100 characters.".into(),
        ));
    }
    let Some(user) = user else {
        return Ok(Json(json!({
            "authenticated": false, "items": [], "total": 0, "page": requested_page,
            "perPage": per_page, "query": query,
        })));
    };
    let (_, mut available) = available_repositories(&state, &user, false).await?;
    if !query.is_empty() {
        let needle = query.to_lowercase();
        available.retain(|item| item.repository.full_name.to_lowercase().contains(&needle));
    }
    available.sort_by(|left, right| {
        left.repository
            .full_name
            .to_lowercase()
            .cmp(&right.repository.full_name.to_lowercase())
    });
    let total = i64::try_from(available.len()).unwrap_or(i64::MAX);
    let (page, offset) = bounded_pagination(requested_page, total, per_page);
    let offset = usize::try_from(offset).unwrap_or(usize::MAX);
    let limit = usize::try_from(per_page).unwrap_or(100);
    let stored_rows = sqlx::query(
        r#"SELECT repo.id,repo.last_synced_at,
          (SELECT COUNT(*) FROM runner_pool_repositories membership
            WHERE membership.repository_id=repo.id) AS pool_count,
          COUNT(DISTINCT wr.id) AS run_count,MAX(wr.github_updated_at) AS last_run_at
        FROM repositories repo JOIN user_installations ui ON ui.installation_id=repo.installation_id
        LEFT JOIN workflow_runs wr ON wr.repository_id=repo.id
        WHERE ui.user_id=? GROUP BY repo.id"#,
    )
    .bind(&user.id)
    .fetch_all(&state.database)
    .await?;
    let stored = stored_rows
        .iter()
        .map(|row| {
            (
                row.get::<i64, _>("id"),
                RepositoryStats {
                    last_synced_at: row.get::<i64, _>("last_synced_at"),
                    pool_count: row.get::<i64, _>("pool_count"),
                    run_count: row.get::<i64, _>("run_count"),
                    last_run_at: row.try_get::<Option<i64>, _>("last_run_at").ok().flatten(),
                },
            )
        })
        .collect::<HashMap<_, _>>();
    let fetched_at = now_millis();
    let items = available
        .into_iter()
        .skip(offset)
        .take(limit)
        .map(|item| {
            let repository = item.repository;
            let stats = stored.get(&repository.id);
            let permission = repository.permissions.as_ref().and_then(|permissions| {
                permissions
                    .iter()
                    .find_map(|(name, allowed)| allowed.then_some(name))
            });
            json!({
                "id": repository.id, "fullName": repository.full_name,
                "private": repository.private, "archived": repository.archived,
                "defaultBranch": repository.default_branch, "htmlUrl": repository.html_url,
                "permission": permission, "connected": stats.is_some(),
                "lastSyncedAt": iso(stats.map_or(fetched_at, |value| value.last_synced_at)),
                "installationId": item.installation.id, "accountLogin": item.installation.account_login,
                "accountType": item.installation.account_type,
                "repositorySelection": item.installation.repository_selection,
                "poolCount": stats.map_or(0, |value| value.pool_count),
                "runCount": stats.map_or(0, |value| value.run_count),
                "lastRunAt": iso_optional(stats.and_then(|value| value.last_run_at)),
            })
        })
        .collect::<Vec<_>>();
    Ok(Json(json!({
        "authenticated": true, "items": items, "total": total, "page": page,
        "perPage": per_page, "query": query,
    })))
}

async fn available_repositories(
    state: &AppState,
    user: &AuthUser,
    require_admin: bool,
) -> ApiResult<(Vec<InstallationAccess>, Vec<AvailableRepository>)> {
    let installations = available_installations(state, user, require_admin).await?;
    let groups = stream::iter(installations.iter().cloned())
        .map(|installation| async move {
            let repositories =
                available_repositories_for_installation(state, user, &installation).await?;
            Ok::<Vec<AvailableRepository>, ApiError>(
                repositories
                    .into_iter()
                    .map(|repository| AvailableRepository {
                        installation: installation.clone(),
                        repository,
                    })
                    .collect::<Vec<_>>(),
            )
        })
        .buffered(4)
        .try_collect::<Vec<_>>()
        .await?;
    let mut available = Vec::new();
    for group in groups {
        available.extend(group);
    }
    Ok((installations, available))
}

async fn available_installations(
    state: &AppState,
    user: &AuthUser,
    require_admin: bool,
) -> ApiResult<Vec<InstallationAccess>> {
    let rows = sqlx::query(
        r#"SELECT i.id,i.account_login,i.account_type,i.repository_selection
           FROM user_installations ui JOIN installations i ON i.id=ui.installation_id
           WHERE ui.user_id=? AND i.suspended_at IS NULL
             AND (?=0 OR ui.permission='admin' OR ?='admin')
           ORDER BY i.account_login"#,
    )
    .bind(&user.id)
    .bind(require_admin)
    .bind(&user.role)
    .fetch_all(&state.database)
    .await?;
    Ok(rows
        .iter()
        .map(|row| InstallationAccess {
            id: row.get::<i64, _>("id"),
            account_login: row.get::<String, _>("account_login"),
            account_type: row.get::<String, _>("account_type"),
            repository_selection: row.get::<String, _>("repository_selection"),
        })
        .collect::<Vec<_>>())
}

async fn available_repositories_for_installation(
    state: &AppState,
    user: &AuthUser,
    installation: &InstallationAccess,
) -> ApiResult<Vec<GitHubRepository>> {
    let token = control_token(state, &user.id, installation.id).await?;
    let first_page: RepositoryPage = state
        .github
        .get("/installation/repositories?per_page=100&page=1", &token)
        .await
        .map_err(ApiError::Internal)?;
    let expected_total = first_page.total_count;
    let mut repositories = first_page.repositories;
    let last_page = expected_total
        .saturating_add(99)
        .div_euclid(100)
        .clamp(1, 100);
    if last_page > 1 {
        let github = &state.github;
        let token = &token;
        let remaining = stream::iter(2..=last_page)
            .map(|page| async move {
                github
                    .get::<RepositoryPage>(
                        &format!("/installation/repositories?per_page=100&page={page}"),
                        token,
                    )
                    .await
                    .map_err(ApiError::Internal)
            })
            .buffered(4)
            .try_collect::<Vec<_>>()
            .await?;
        for page in remaining {
            repositories.extend(page.repositories);
        }
    }
    let loaded = i64::try_from(repositories.len()).unwrap_or(i64::MAX);
    if loaded < expected_total {
        return Err(ApiError::Internal(anyhow::anyhow!(
            "GitHub returned {loaded} of {expected_total} repositories for installation {}",
            installation.id
        )));
    }
    Ok(repositories)
}

async fn selected_available_repositories(
    state: &AppState,
    user: &AuthUser,
    repository_ids: &[i64],
) -> ApiResult<Vec<AvailableRepository>> {
    let requested = repository_ids.iter().copied().collect::<HashSet<_>>();
    let (_, available) = available_repositories(state, user, true).await?;
    let mut selected = available
        .into_iter()
        .filter(|item| requested.contains(&item.repository.id) && !item.repository.archived)
        .collect::<Vec<_>>();
    if selected.len() != requested.len() {
        return Err(ApiError::BadRequest(
            "One or more selected repositories are unavailable or you cannot administer their GitHub App installation."
                .into(),
        ));
    }
    selected.sort_by_key(|item| item.repository.id);
    Ok(selected)
}

async fn selected_bitbucket_connections(
    state: &AppState,
    user: &AuthUser,
    connection_ids: &[String],
) -> ApiResult<Vec<String>> {
    if connection_ids.is_empty() {
        return Ok(Vec::new());
    }
    require_system_admin(user)?;
    let mut requested = connection_ids.to_vec();
    requested.sort();
    requested.dedup();
    let mut selected = Vec::with_capacity(requested.len());
    for connection_id in &requested {
        let connection =
            sqlx::query_scalar::<_, String>("SELECT id FROM bitbucket_connections WHERE id=?")
                .bind(connection_id)
                .fetch_optional(&state.database)
                .await?;
        if let Some(connection) = connection {
            selected.push(connection);
        }
    }
    if selected.len() != requested.len() {
        return Err(ApiError::BadRequest(
            "One or more Bitbucket workspace connections do not exist.".into(),
        ));
    }
    Ok(selected)
}

async fn next_bitbucket_connection(
    state: &AppState,
    pool_id: &str,
) -> ApiResult<Option<BitbucketPoolConnection>> {
    sqlx::query_as(
        r#"SELECT connection.id,connection.workspace,connection.workspace_uuid,connection.access_token_key
           FROM runner_pool_bitbucket_connections membership
           JOIN bitbucket_connections connection ON connection.id=membership.connection_id
           WHERE membership.pool_id=?
             AND NOT EXISTS (
               SELECT 1 FROM runners runner
               WHERE runner.pool_id=membership.pool_id
                 AND runner.ci_platform='bitbucket'
                 AND runner.bitbucket_connection_id=connection.id
                 AND runner.deleted_at IS NULL
                 AND runner.status IN ('starting','online','idle','busy','paused','stopped')
             )
           ORDER BY membership.created_at,connection.id LIMIT 1"#,
    )
    .bind(pool_id)
    .fetch_optional(&state.database)
    .await
    .map_err(Into::into)
}

fn bitbucket_runner_labels(pool_name: &str, labels: &[String]) -> ApiResult<Vec<String>> {
    let mut output = vec![format!("gridops.{}", pool_name.replace('-', "."))];
    output.extend(
        labels
            .iter()
            .filter(|label| label.as_str() != pool_name)
            .cloned(),
    );
    output.sort();
    output.dedup();
    if output.len() > 10
        || output.iter().any(|label| {
            label.is_empty()
                || !label.chars().all(|character| {
                    character.is_ascii_lowercase() || character.is_ascii_digit() || character == '.'
                })
        })
    {
        return Err(ApiError::BadRequest(
            "Bitbucket runner labels must use lowercase letters, numbers, and dots; at most 10 are allowed."
                .into(),
        ));
    }
    Ok(output)
}

pub async fn search(
    State(state): State<AppState>,
    Query(query): Query<SearchQuery>,
    user: AuthUser,
) -> ApiResult<Json<Value>> {
    let query = query.q.trim();
    if !(2..=100).contains(&query.len()) {
        return Err(ApiError::BadRequest(
            "Search requires 2-100 characters.".into(),
        ));
    }
    let pattern = like_pattern(query);
    let rows = sqlx::query(concat!(
        r#"SELECT kind,id,title,subtitle,href,state FROM (
          SELECT 'repository' AS kind,CAST(repo.id AS TEXT) AS id,repo.full_name AS title,
            i.account_login AS subtitle,'/repositories' AS href,repo.full_name AS sort_value,
            NULL AS state,0 AS recency
          FROM repositories repo JOIN installations i ON i.id=repo.installation_id
          JOIN user_installations ui ON ui.installation_id=repo.installation_id
          WHERE ui.user_id=? AND repo.full_name LIKE ? ESCAPE '\'
          UNION ALL
          SELECT 'runner pool',p.id,p.name,COALESCE(repo.full_name,i.account_login),
            '/runner-pools/' || p.id,p.name,p.state,0
          FROM runner_pools p JOIN installations i ON i.id=p.installation_id
          LEFT JOIN repositories repo ON repo.id=p.repository_id
          WHERE p.name LIKE ? ESCAPE '\' AND EXISTS (
            SELECT 1 FROM runner_pool_installations mapped WHERE mapped.pool_id=p.id
          ) AND NOT EXISTS (
            SELECT 1 FROM runner_pool_installations mapped WHERE mapped.pool_id=p.id
              AND NOT EXISTS (SELECT 1 FROM user_installations access
                WHERE access.user_id=? AND access.installation_id=mapped.installation_id)
          )
          UNION ALL
          SELECT 'runner',r.id,r.name,p.name,'/runners',r.name,r.status,0 FROM runners r
          JOIN runner_pools p ON p.id=r.pool_id
          WHERE r.deleted_at IS NULL AND r.name LIKE ? ESCAPE '\' AND EXISTS (
            SELECT 1 FROM runner_pool_installations mapped WHERE mapped.pool_id=p.id
          ) AND NOT EXISTS (
            SELECT 1 FROM runner_pool_installations mapped WHERE mapped.pool_id=p.id
              AND NOT EXISTS (SELECT 1 FROM user_installations access
                WHERE access.user_id=? AND access.installation_id=mapped.installation_id)
          )
          UNION ALL
          SELECT 'workflow run',CAST(wr.id AS TEXT),wr.workflow_name || ' #' || wr.run_number,
            repo.full_name || COALESCE(' · ' || wr.head_branch,''),
            '/workflow-runs/' || wr.id,wr.workflow_name,
            CASE WHEN wr.status='completed' THEN COALESCE(wr.conclusion,'completed') ELSE "#,
        run_status!(),
        r#" END,
            wr.github_created_at FROM workflow_runs wr
          JOIN repositories repo ON repo.id=wr.repository_id
          JOIN user_installations ui ON ui.installation_id=repo.installation_id
          WHERE ui.user_id=? AND (wr.workflow_name LIKE ? ESCAPE '\' OR repo.full_name LIKE ? ESCAPE '\')
        ) ORDER BY sort_value,recency DESC LIMIT 12"#,
    ))
    .bind(&user.id).bind(&pattern).bind(&pattern).bind(&user.id)
    .bind(&pattern).bind(&user.id).bind(&user.id).bind(&pattern).bind(&pattern)
    .fetch_all(&state.database).await?;
    let items = rows
        .iter()
        .map(|row| {
            json!({
                "kind": row.get::<String,_>("kind"), "id": row.get::<String,_>("id"),
                "title": row.get::<String,_>("title"), "subtitle": row.get::<String,_>("subtitle"),
                "href": row.get::<String,_>("href"), "state": row.get::<Option<String>,_>("state"),
            })
        })
        .collect::<Vec<_>>();
    Ok(Json(json!(items)))
}

/// One page of the pool list, with each pool's runner counts.
const POOL_LIST: &str = r#"SELECT p.id,p.name,p.scope,p.mode,p.provider,p.providers,p.labels,p.image,
          p.docker_image,p.tart_image,p.macos_runtime,p.desired_count,p.min_count,
          p.max_count,CAST(p.cpu_limit AS REAL) AS cpu_limit,p.memory_limit_mb,p.paused,p.state,
          p.choose_first,p.choose_last,p.per_run_runners,
          p.provision_failure_count,p.provision_retry_at,p.provision_circuit_open,i.account_login,
          (SELECT w.reason FROM runner_pool_waits w WHERE w.pool_id=p.id AND p.state IN ('waiting','provider-unavailable')) AS provision_wait_reason,
          CASE WHEN NOT EXISTS (
            SELECT 1 FROM runner_pool_installations mapped WHERE mapped.pool_id=p.id
              AND NOT EXISTS (SELECT 1 FROM user_installations manage
                WHERE manage.user_id=? AND manage.installation_id=mapped.installation_id
                  AND manage.permission='admin')
          ) THEN 'admin' ELSE 'read' END AS installation_permission,
          repo.full_name AS repository,
          (SELECT COUNT(*) FROM runner_pool_repositories membership WHERE membership.pool_id=p.id) AS repository_count,
          (SELECT COUNT(*) FROM runner_pool_installations mapped WHERE mapped.pool_id=p.id) AS account_count,
          -- A pool with no runners still joins one all-NULL row, which is not a runner.
          COUNT(r.id) AS total_runners,
          COUNT(CASE WHEN r.status IN ('online','idle','busy') THEN 1 END) AS online_runners,
          COUNT(CASE WHEN r.busy=1 THEN 1 END) AS busy_runners,
          COUNT(CASE WHEN r.status='failed' THEN 1 END) AS failed_runners,
          COUNT(CASE WHEN r.configuration_version < p.configuration_version THEN 1 END) AS outdated_runners,
          p.created_at FROM runner_pools p
        JOIN installations i ON i.id=p.installation_id LEFT JOIN repositories repo ON repo.id=p.repository_id
        LEFT JOIN runners r ON r.pool_id=p.id AND r.deleted_at IS NULL
        WHERE EXISTS (SELECT 1 FROM runner_pool_installations mapped WHERE mapped.pool_id=p.id)
          AND NOT EXISTS (
            SELECT 1 FROM runner_pool_installations mapped WHERE mapped.pool_id=p.id
              AND NOT EXISTS (SELECT 1 FROM user_installations access
                WHERE access.user_id=? AND access.installation_id=mapped.installation_id)
          )
        GROUP BY p.id ORDER BY p.created_at DESC
        LIMIT ? OFFSET ?"#;

pub async fn runner_pools(
    State(state): State<AppState>,
    Query(query): Query<PaginationQuery>,
    OptionalPoolUser(user, ..): OptionalPoolUser<PoolsRead>,
) -> ApiResult<Json<Value>> {
    let (requested_page, per_page) = pagination(query.page, query.per_page);
    let Some(user) = user else {
        return Ok(empty_paginated_page(requested_page, per_page));
    };
    let total = sqlx::query_scalar::<_, i64>(
        r#"SELECT COUNT(*) FROM runner_pools p
        WHERE EXISTS (SELECT 1 FROM runner_pool_installations mapped WHERE mapped.pool_id=p.id)
          AND NOT EXISTS (
            SELECT 1 FROM runner_pool_installations mapped WHERE mapped.pool_id=p.id
              AND NOT EXISTS (SELECT 1 FROM user_installations access
                WHERE access.user_id=? AND access.installation_id=mapped.installation_id)
          )"#,
    )
    .bind(&user.id)
    .fetch_one(&state.database)
    .await?;
    let (page, offset) = bounded_pagination(requested_page, total, per_page);
    let rows = sqlx::query(POOL_LIST)
        .bind(&user.id)
        .bind(&user.id)
        .bind(per_page)
        .bind(offset)
        .fetch_all(&state.database)
        .await?;
    let blocked_pools = gridops_core::builtin_host::blocked_pool_ids(&state.database)
        .await
        .map_err(ApiError::Internal)?;
    let pool_ids = rows
        .iter()
        .map(|row| row.get::<String, _>("id"))
        .collect::<Vec<_>>();
    let mut gitlab_connections = gitlab::pools_gitlab_connections(&state, &pool_ids).await?;
    let items = rows.iter().map(|row| json!({
        "cannotRun": cannot_run(blocked_pools.contains(&row.get::<String,_>("id"))),
        "gitlabConnections": gitlab_connections.remove(&row.get::<String,_>("id")).unwrap_or_default(),
        "id": row.get::<String,_>("id"), "name": row.get::<String,_>("name"), "scope": row.get::<String,_>("scope"),
        "mode": row.get::<String,_>("mode"), "provider": row.get::<String,_>("provider"),
        "providers": json_array(row.get::<&str,_>("providers")),
        "labels": json_array(row.get::<&str,_>("labels")), "image": row.get::<String,_>("image"),
        "dockerImage": row.get::<String,_>("docker_image"), "tartImage": row.get::<String,_>("tart_image"),
        "macosRuntime": row.get::<String,_>("macos_runtime"),
        "desiredCount": row.get::<i64,_>("desired_count"), "minCount": row.get::<i64,_>("min_count"), "maxCount": row.get::<i64,_>("max_count"),
        "cpuLimit": row.get::<f64,_>("cpu_limit"), "memoryLimitMb": row.get::<i64,_>("memory_limit_mb"),
        "paused": row.get::<bool,_>("paused"), "state": row.get::<String,_>("state"), "accountLogin": row.get::<String,_>("account_login"),
        "chooseFirst": row.get::<bool,_>("choose_first"), "chooseLast": row.get::<bool,_>("choose_last"),
        "perRunRunners": row.get::<bool,_>("per_run_runners"),
        "provisionFailureCount": row.get::<i64,_>("provision_failure_count"),
        "provisionRetryAt": iso_optional(row.try_get::<Option<i64>,_>("provision_retry_at").ok().flatten()),
        "provisionCircuitOpen": row.get::<bool,_>("provision_circuit_open"),
        "provisionWaitReason": row.try_get::<Option<String>,_>("provision_wait_reason").ok().flatten(),
        "repository": row.try_get::<Option<String>,_>("repository").ok().flatten(), "repositoryCount": row.get::<i64,_>("repository_count"),
        "accountCount": row.get::<i64,_>("account_count"), "totalRunners": row.get::<i64,_>("total_runners"),
        "onlineRunners": row.get::<i64,_>("online_runners"), "busyRunners": row.get::<i64,_>("busy_runners"),
        "failedRunners": row.get::<i64,_>("failed_runners"), "outdatedRunners": row.get::<i64,_>("outdated_runners"),
        "canManage": user.role == "admin" || row.get::<String,_>("installation_permission") == "admin",
        "createdAt": iso(row.get::<i64,_>("created_at")),
    })).collect::<Vec<_>>();
    Ok(paginated_page(&items, total, page, per_page))
}

pub async fn runner_pool(
    State(state): State<AppState>,
    Path(pool_id): Path<String>,
    PoolUser(user, ..): PoolUser<PoolsRead>,
) -> ApiResult<Json<Value>> {
    let pool = pool_access(&state, &user, &pool_id).await?;
    let additional_labels = json_array(&pool.labels)
        .into_iter()
        .filter(|label| label != &pool.name)
        .collect::<Vec<_>>();
    let repository = pool
        .repository_owner
        .as_ref()
        .zip(pool.repository_name.as_ref())
        .map(|(owner, repository)| format!("{owner}/{repository}"));
    let mut repositories = sqlx::query(
        r#"SELECT repo.id,repo.installation_id,repo.full_name,repo.private,
          EXISTS (SELECT 1 FROM runner_pool_priority_repositories flagged
            WHERE flagged.pool_id=membership.pool_id AND flagged.repository_id=repo.id) AS prioritised,
          installation.account_login,installation.account_type
          FROM runner_pool_repositories membership
           JOIN repositories repo ON repo.id=membership.repository_id
           JOIN installations installation ON installation.id=repo.installation_id
           WHERE membership.pool_id=? ORDER BY membership.created_at,repo.id"#,
    )
    .bind(&pool_id)
    .fetch_all(&state.database)
    .await?
    .into_iter()
    .map(|row| {
        json!({
            "id": row.get::<i64, _>("id"),
            "installationId": row.get::<i64, _>("installation_id"),
            "accountLogin": row.get::<String, _>("account_login"),
            "accountType": row.get::<String, _>("account_type"),
            "fullName": row.get::<String, _>("full_name"),
            "private": row.get::<bool, _>("private"),
            "prioritised": row.get::<bool, _>("prioritised"),
        })
    })
    .collect::<Vec<_>>();
    let priority_repository_ids = repositories
        .iter()
        .filter(|repository| repository["prioritised"] == true)
        .map(|repository| repository["id"].clone())
        .collect::<Vec<_>>();
    let priority_wait_minutes: i64 = sqlx::query_scalar(
        "SELECT COALESCE((SELECT wait_minutes FROM runner_pool_priorities WHERE pool_id=?),10)",
    )
    .bind(&pool_id)
    .fetch_one(&state.database)
    .await?;
    if repositories.is_empty()
        && let Some(repository_id) = pool.repository_id
        && let Some(repository) = &repository
    {
        repositories.push(json!({
            "id": repository_id, "installationId": pool.installation_id,
            "accountLogin": pool.account_login, "accountType": "Unknown",
            "fullName": repository, "private": false
        }));
    }
    let repository_ids = repositories
        .iter()
        .filter_map(|repository| repository.get("id").and_then(Value::as_i64))
        .collect::<Vec<_>>();
    let bitbucket_connections = sqlx::query(
        r#"SELECT connection.id,connection.name,connection.workspace,connection.workspace_uuid
           FROM runner_pool_bitbucket_connections membership
           JOIN bitbucket_connections connection ON connection.id=membership.connection_id
           WHERE membership.pool_id=? ORDER BY membership.created_at,connection.id"#,
    )
    .bind(&pool_id)
    .fetch_all(&state.database)
    .await?
    .into_iter()
    .map(|row| {
        json!({
            "id": row.get::<String,_>("id"),
            "name": row.get::<String,_>("name"),
            "workspace": row.get::<String,_>("workspace"),
            "workspaceUuid": row.get::<String,_>("workspace_uuid"),
        })
    })
    .collect::<Vec<_>>();
    let bitbucket_connection_ids = bitbucket_connections
        .iter()
        .filter_map(|connection| connection.get("id").and_then(Value::as_str))
        .collect::<Vec<_>>();
    let gitlab_connections = gitlab::pool_gitlab_connections(&state, &pool_id).await?;
    let gitlab_connection_ids = gitlab_connections
        .iter()
        .filter_map(|connection| connection.get("id").and_then(Value::as_str))
        .collect::<Vec<_>>();
    let runner_host = manager_resource_capacity(&state).await;
    let (max_cpu_limit, max_memory_limit_mb) = (runner_host.cpu, runner_host.memory_mb);
    let builtin_enabled = builtin_host_enabled(&state).await;
    let blocked = gridops_core::builtin_host::pool_blocked(&state.database, &pool_id)
        .await
        .map_err(ApiError::Internal)?;
    let mut detail = json!({
        "id": pool_id,
        "installationId": pool.installation_id,
        "repositoryId": pool.repository_id,
        "repository": repository,
        "repositoryIds": repository_ids,
        "repositories": repositories,
        "bitbucketConnectionIds": bitbucket_connection_ids,
        "bitbucketConnections": bitbucket_connections,
        "accountLogin": pool.account_login,
        "name": pool.name,
        "scope": pool.scope,
        "mode": pool.mode,
        "provider": pool.provider,
        "providers": json_array(&pool.providers),
        "labels": additional_labels,
        "image": pool.image,
        "dockerImage": pool.docker_image,
        "tartImage": pool.tart_image,
        "macosRuntime": pool.macos_runtime,
        "desiredCount": pool.desired_count,
        "minCount": pool.min_count,
        "maxCount": pool.max_count,
        "cpuLimit": pool.cpu_limit,
        "memoryLimitMb": pool.memory_limit_mb,
        "runnerGroupId": pool.runner_group_id,
        "paused": pool.paused,
        "state": pool.state,
        "autoscalingEnabled": pool.autoscaling_enabled,
        "queueScaleFactor": pool.queue_scale_factor,
        "idleTimeoutMinutes": pool.idle_timeout_minutes,
        "priorityRepositoryIds": priority_repository_ids,
        "priorityWaitMinutes": priority_wait_minutes,
        "maxCpuLimit": max_cpu_limit,
        "maxMemoryLimitMb": max_memory_limit_mb,
        "runnerHost": runner_host.host,
        "configurationVersion": pool.configuration_version,
        "provisionFailureCount": pool.provision_failure_count,
        "provisionRetryAt": iso_optional(pool.provision_retry_at),
        "provisionCircuitOpen": pool.provision_circuit_open,
        "provisionWaitReason": pool.provision_wait_reason,
        "canManage": user.role == "admin" || pool.installation_permission == "admin",
    });
    detail["gitlabConnectionIds"] = json!(gitlab_connection_ids);
    detail["gitlabConnections"] = json!(gitlab_connections);
    detail["runUntagged"] = json!(pool.run_untagged);
    detail["chooseFirst"] = json!(pool.choose_first);
    detail["chooseLast"] = json!(pool.choose_last);
    detail["perRunRunners"] = json!(pool.per_run_runners);
    detail["builtinRunnerHostEnabled"] = json!(builtin_enabled);
    detail["cannotRun"] = cannot_run(blocked);
    Ok(Json(detail))
}

pub async fn runner_pool_events(
    State(state): State<AppState>,
    Path(pool_id): Path<String>,
    Query(query): Query<PaginationQuery>,
    PoolUser(user, ..): PoolUser<PoolsRead>,
) -> ApiResult<Json<Value>> {
    // Reuse the pool access check so lifecycle details never cross an
    // installation boundary, even when a user knows another pool's id.
    pool_access(&state, &user, &pool_id).await?;
    let (requested_page, per_page) = pagination(query.page, query.per_page);
    let total = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM runner_events WHERE pool_id=?")
        .bind(&pool_id)
        .fetch_one(&state.database)
        .await?;
    let (page, offset) = bounded_pagination(requested_page, total, per_page);
    let rows = sqlx::query(
        r#"SELECT id,runner_id,level,event,message,metadata,created_at
        FROM runner_events WHERE pool_id=?
        ORDER BY created_at DESC LIMIT ? OFFSET ?"#,
    )
    .bind(&pool_id)
    .bind(per_page)
    .bind(offset)
    .fetch_all(&state.database)
    .await?;
    let capacity_snapshot = if rows
        .iter()
        .any(|row| row.get::<String, _>("event") == "Runner provisioning waiting")
    {
        manager_json(&state, Method::GET, "v1/health", None)
            .await
            .ok()
            .and_then(|value| value.get("capacity").cloned())
    } else {
        None
    };
    let items = rows
        .iter()
        .map(|row| {
            let mut item = json!({
                "id": row.get::<String, _>("id"),
                "runnerId": row.try_get::<Option<String>, _>("runner_id").ok().flatten(),
                "level": row.get::<String, _>("level"),
                "event": row.get::<String, _>("event"),
                "message": row.get::<String, _>("message"),
                "metadata": row.get::<String, _>("metadata"),
                "createdAt": iso(row.get::<i64, _>("created_at")),
            });
            if row.get::<String, _>("event") == "Runner provisioning waiting"
                && let Some(snapshot) = &capacity_snapshot
            {
                item["capacitySnapshot"] = snapshot.clone();
            }
            item
        })
        .collect::<Vec<_>>();
    Ok(paginated_page(&items, total, page, per_page))
}

pub async fn update_runner_pool(
    State(state): State<AppState>,
    Path(pool_id): Path<String>,
    PoolWriteUser(user, ..): PoolWriteUser<PoolsManage>,
    Json(input): Json<UpdateRunnerPool>,
) -> ApiResult<Json<Value>> {
    let pool = pool_access(&state, &user, &pool_id).await?;
    // The body does not say whether the pool is a GitLab pool, so the rules
    // that depend on it run once the pool is loaded (issue #172), and before
    // the admin check so a reader's invalid body is still a 400.
    input
        .validate(pool.scope == "gitlab")
        .map_err(ApiError::BadRequest)?;
    assert_pool_admin(&state, &user, &pool_id).await?;
    refuse_while_deleting(&pool)?;
    let existing_repository_ids = sqlx::query_scalar::<_, i64>(
        "SELECT repository_id FROM runner_pool_repositories WHERE pool_id=? ORDER BY created_at,repository_id",
    )
    .bind(&pool_id)
    .fetch_all(&state.database)
    .await?;
    let priority_repository_ids = match &input.priority_repository_ids {
        Some(ids) => ids.iter().copied().collect::<HashSet<_>>(),
        None => sqlx::query_scalar::<_, i64>(
            "SELECT repository_id FROM runner_pool_priority_repositories WHERE pool_id=?",
        )
        .bind(&pool_id)
        .fetch_all(&state.database)
        .await?
        .into_iter()
        .collect(),
    };
    let existing_bitbucket_connection_ids = sqlx::query_scalar::<_, String>(
        "SELECT connection_id FROM runner_pool_bitbucket_connections WHERE pool_id=? ORDER BY created_at,connection_id",
    )
    .bind(&pool_id)
    .fetch_all(&state.database)
    .await?;
    let bitbucket_connection_ids = input
        .bitbucket_connection_ids
        .clone()
        .unwrap_or_else(|| existing_bitbucket_connection_ids.clone());
    let bitbucket_connections =
        selected_bitbucket_connections(&state, &user, &bitbucket_connection_ids).await?;
    let existing_gitlab_connection_ids =
        gitlab::pool_gitlab_connection_ids(&state, &pool_id).await?;
    let gitlab_connection_ids = input
        .gitlab_connection_ids
        .clone()
        .unwrap_or_else(|| existing_gitlab_connection_ids.clone());
    // A pool never moves between GitLab and the other platforms: the scope
    // it was created with decides which targets it may have.
    if pool.scope == "gitlab" {
        if gitlab_connection_ids.is_empty() {
            return Err(ApiError::BadRequest(
                "A GitLab pool needs at least one GitLab connection.".into(),
            ));
        }
        if !bitbucket_connections.is_empty() || input.repository_ids.is_some() {
            return Err(ApiError::BadRequest(
                "A GitLab pool can't also serve GitHub repositories or Bitbucket workspaces."
                    .into(),
            ));
        }
    } else if !gitlab_connection_ids.is_empty() {
        return Err(ApiError::BadRequest(
            "Only a GitLab pool can serve GitLab connections; create a GitLab pool instead.".into(),
        ));
    }
    let gitlab_connections =
        gitlab::selected_gitlab_connections(&state, &user, &gitlab_connection_ids).await?;
    // GitLab fixes untagged-job pickup when a runner registers, so it only
    // means something for a GitLab pool.
    let run_untagged = if pool.scope == "gitlab" {
        input.run_untagged.unwrap_or(pool.run_untagged)
    } else {
        pool.run_untagged
    };
    // "Choose first" and "Choose last" (#310): a field left out keeps the
    // stored value, and the pair is checked as it will be stored, so a stored
    // Choose first plus a body of `chooseLast: true` is refused here, never by
    // the table's CHECK.
    let choose_first = input.choose_first.unwrap_or(pool.choose_first);
    let choose_last = input.choose_last.unwrap_or(pool.choose_last);
    validate_pool_choice(choose_first, choose_last).map_err(ApiError::BadRequest)?;
    let per_run_runners = input.per_run_runners.unwrap_or(pool.per_run_runners);
    let repository_ids = if pool.scope == "repository" {
        input.repository_ids.clone().unwrap_or_else(|| {
            if existing_repository_ids.is_empty() {
                pool.repository_id.into_iter().collect()
            } else {
                existing_repository_ids.clone()
            }
        })
    } else {
        Vec::new()
    };
    if pool.scope == "repository" && repository_ids.is_empty() {
        return Err(ApiError::BadRequest(
            "A repository pool requires at least one repository.".into(),
        ));
    }
    if input.priority_repository_ids.is_some()
        && !priority_repository_ids
            .iter()
            .all(|id| repository_ids.contains(id))
    {
        return Err(ApiError::BadRequest(
            "Only repositories in the pool can be prioritised.".into(),
        ));
    }
    if i64::try_from(repository_ids.len()).unwrap_or(i64::MAX) > input.max_count {
        return Err(ApiError::BadRequest(
            "Repository count cannot exceed maximum runner capacity.".into(),
        ));
    }
    if input.repository_ids.is_some() && pool.scope != "repository" {
        return Err(ApiError::BadRequest(
            "Organization pools use runner-group repository access.".into(),
        ));
    }
    let selected = if input.repository_ids.is_some() {
        selected_available_repositories(&state, &user, &repository_ids).await?
    } else {
        Vec::new()
    };
    for item in &selected {
        upsert_repository(&state, item.installation.id, &item.repository).await?;
    }
    let primary_installation_id = selected
        .first()
        .map_or(pool.installation_id, |item| item.installation.id);
    let labels = normalized_pool_labels(&input.name, &input.labels)?;
    if !bitbucket_connections.is_empty() {
        bitbucket_runner_labels(&input.name, &labels)?;
    }
    let encoded_labels =
        serde_json::to_string(&labels).map_err(|error| ApiError::Internal(error.into()))?;
    let providers = input.selected_providers();
    let primary_provider = providers
        .first()
        .cloned()
        .ok_or_else(|| ApiError::BadRequest("Choose at least one runner provider.".into()))?;
    let encoded_providers =
        serde_json::to_string(&providers).map_err(|error| ApiError::Internal(error.into()))?;
    let docker_image = input.selected_docker_image();
    let tart_image = input.selected_tart_image();
    let macos_runtime = input.selected_macos_runtime();
    let primary_image = if primary_provider == "tart" {
        &tart_image
    } else {
        &docker_image
    };
    // Only GitHub organization pools use a runner group.
    let runner_group_id = if matches!(pool.scope.as_str(), "repository" | "gitlab") {
        1
    } else {
        input.runner_group_id
    };
    let existing = existing_repository_ids.into_iter().collect::<HashSet<_>>();
    let requested = repository_ids.iter().copied().collect::<HashSet<_>>();
    let repositories_changed = existing != requested;
    let bitbucket_connections_changed = existing_bitbucket_connection_ids
        .iter()
        .collect::<HashSet<_>>()
        != bitbucket_connections.iter().collect::<HashSet<_>>();
    let gitlab_connections_changed = existing_gitlab_connection_ids
        .iter()
        .collect::<HashSet<_>>()
        != gitlab_connections.iter().collect::<HashSet<_>>();
    let runtime_changed = pool.name != input.name
        || pool.mode != input.mode
        || pool.provider != primary_provider
        || pool.providers != encoded_providers
        || pool.labels != encoded_labels
        || pool.image != primary_image.as_str()
        // An image is only stored for a provider the pool uses (#103). One
        // left over for an unused provider is dropped here, but no runner used
        // it, so that alone replaces nothing; adding or removing a provider
        // already counts above.
        || (providers.iter().any(|provider| provider == "docker")
            && pool.docker_image != docker_image)
        || (providers.iter().any(|provider| provider == "tart") && pool.tart_image != tart_image)
        // Switching between VM and native changes how every runner executes, so
        // it has to roll the existing ones rather than apply to new ones only.
        || pool.macos_runtime != macos_runtime
        || (pool.cpu_limit - input.cpu_limit).abs() > f64::EPSILON
        || pool.memory_limit_mb != input.memory_limit_mb
        || pool.runner_group_id != runner_group_id
        || repositories_changed
        || bitbucket_connections_changed
        // A GitLab runner registers for its connection's scope and with the
        // pool's untagged-job choice, so a change to either rolls the runners.
        || gitlab_connections_changed
        || pool.run_untagged != run_untagged;
    let version_increment = i64::from(runtime_changed);
    let now = now_millis();
    // The write lock comes first: a fleet save must not make the platforms
    // persistent between this check and the update (#420).
    let mut transaction = state.database.begin_with("BEGIN IMMEDIATE").await?;
    let modes = per_run_modes(&mut *transaction, &pool_id).await?;
    validate_per_run_mode(
        modes,
        PerRunModes {
            per_run: per_run_runners,
            pool_persistent: input.mode == "persistent",
            ..modes
        },
    )
    .map_err(|message| ApiError::BadRequest(message.into()))?;
    // An automatic limit is not the form's to set (#461), as long as the pool runs on machines.
    let max_count = if gridops_core::fleet::limits::is_kept_automatic(&mut *transaction, &pool_id)
        .await
        .map_err(|error| ApiError::Internal(error.into()))?
    {
        pool.max_count.max(input.min_count).max(1)
    } else {
        input.max_count
    };
    let result = sqlx::query(
        r#"UPDATE runner_pools SET installation_id=?,name=?,mode=?,provider=?,providers=?,labels=?,image=?,docker_image=?,tart_image=?,macos_runtime=?,desired_count=?,min_count=?,
          max_count=?,cpu_limit=?,memory_limit_mb=?,ephemeral=?,runner_group_id=?,run_untagged=?,
          choose_first=?,choose_last=?,per_run_runners=?,
          autoscaling_enabled=?,queue_scale_factor=?,idle_timeout_minutes=?,
          repository_id=?,
          configuration_version=configuration_version+?,
          provision_failure_count=0,provision_retry_at=NULL,provision_circuit_open=0,
          state=CASE WHEN ?=1 AND paused=0 THEN 'updating' ELSE state END,updated_at=? WHERE id=?"#,
    )
    .bind(primary_installation_id)
    .bind(&input.name)
    .bind(&input.mode)
    .bind(&primary_provider)
    .bind(&encoded_providers)
    .bind(&encoded_labels)
    .bind(primary_image)
    .bind(&docker_image)
    .bind(&tart_image)
    .bind(&macos_runtime)
    .bind(input.desired_count)
    .bind(input.min_count)
    .bind(max_count)
    .bind(input.cpu_limit)
    .bind(input.memory_limit_mb)
    .bind(input.mode == "ephemeral")
    .bind(runner_group_id)
    .bind(run_untagged)
    .bind(choose_first)
    .bind(choose_last)
    .bind(per_run_runners)
    .bind(input.autoscaling_enabled)
    .bind(input.queue_scale_factor)
    .bind(input.idle_timeout_minutes)
    .bind(repository_ids.first().copied())
    .bind(version_increment)
    .bind(runtime_changed)
    .bind(now)
    .bind(&pool_id)
    .execute(&mut *transaction)
    .await;
    if let Err(sqlx::Error::Database(error)) = &result
        && error.is_unique_violation()
    {
        return Err(ApiError::Conflict(
            "A runner pool with this name already exists for the installation.".into(),
        ));
    }
    result?;
    if pool.scope == "repository" {
        sqlx::query("DELETE FROM runner_pool_repositories WHERE pool_id=?")
            .bind(&pool_id)
            .execute(&mut *transaction)
            .await?;
        for (position, repository_id) in repository_ids.iter().enumerate() {
            sqlx::query(
                "INSERT INTO runner_pool_repositories (pool_id,repository_id,created_at) VALUES (?,?,?)",
            )
            .bind(&pool_id)
            .bind(repository_id)
            .bind(now.saturating_add(i64::try_from(position).unwrap_or(i64::MAX)))
            .execute(&mut *transaction)
            .await?;
            // Rewriting the membership cleared its priorities.
            if priority_repository_ids.contains(repository_id) {
                sqlx::query(
                    "INSERT INTO runner_pool_priority_repositories (pool_id,repository_id,created_at) VALUES (?,?,?)",
                )
                .bind(&pool_id)
                .bind(repository_id)
                .bind(now)
                .execute(&mut *transaction)
                .await?;
            }
        }
        if let Some(minutes) = input.priority_wait_minutes {
            sqlx::query(
                "INSERT INTO runner_pool_priorities (pool_id,wait_minutes,updated_at) VALUES (?,?,?)
                 ON CONFLICT(pool_id) DO UPDATE SET wait_minutes=excluded.wait_minutes,updated_at=excluded.updated_at",
            )
            .bind(&pool_id)
            .bind(minutes)
            .bind(now)
            .execute(&mut *transaction)
            .await?;
        }
    }
    sqlx::query("DELETE FROM runner_pool_bitbucket_connections WHERE pool_id=?")
        .bind(&pool_id)
        .execute(&mut *transaction)
        .await?;
    for (position, connection_id) in bitbucket_connections.iter().enumerate() {
        sqlx::query(
            "INSERT INTO runner_pool_bitbucket_connections (pool_id,connection_id,created_at) VALUES (?,?,?)",
        )
        .bind(&pool_id)
        .bind(connection_id)
        .bind(now.saturating_add(i64::try_from(position).unwrap_or(i64::MAX)))
        .execute(&mut *transaction)
        .await?;
    }
    sqlx::query("DELETE FROM runner_pool_gitlab_connections WHERE pool_id=?")
        .bind(&pool_id)
        .execute(&mut *transaction)
        .await?;
    for (position, connection_id) in gitlab_connections.iter().enumerate() {
        sqlx::query(
            "INSERT INTO runner_pool_gitlab_connections (pool_id,connection_id,created_at) VALUES (?,?,?)",
        )
        .bind(&pool_id)
        .bind(connection_id)
        .bind(now.saturating_add(i64::try_from(position).unwrap_or(i64::MAX)))
        .execute(&mut *transaction)
        .await?;
    }
    transaction.commit().await?;
    // The form sends a maximum, also for a pool whose limit is automatic (#461).
    gridops_core::fleet::limits::refresh_after_a_change(&state.database).await;
    audit(
        &state,
        &user,
        "runner_pool.updated",
        "runner_pool",
        Some(&pool_id),
        json!({
            "name": input.name,
            "providers": providers,
            "desiredCount": input.desired_count,
            "runtimeConfigurationChanged": runtime_changed,
            "repositoryIds": repository_ids,
            "priorityRepositoryIds": repository_ids
                .iter()
                .filter(|id| priority_repository_ids.contains(id))
                .collect::<Vec<_>>(),
            "priorityWaitMinutes": input.priority_wait_minutes,
            "bitbucketConnectionIds": bitbucket_connections,
            "gitlabConnectionIds": gitlab_connections,
            "runUntagged": run_untagged,
            "chooseFirst": choose_first,
            "chooseLast": choose_last,
            "perRunRunners": per_run_runners,
            "configurationVersion": pool.configuration_version + version_increment,
        }),
    )
    .await?;
    Ok(Json(json!({
        "ok": true,
        "configurationVersion": pool.configuration_version + version_increment,
        "rollingReplacement": runtime_changed,
    })))
}

pub async fn runners(
    State(state): State<AppState>,
    Query(query): Query<RunnersQuery>,
    OptionalAuth(user): OptionalAuth,
) -> ApiResult<Json<Value>> {
    let (requested_page, per_page) = pagination(query.page, query.per_page);
    let Some(user) = user else {
        return Ok(empty_paginated_page(requested_page, per_page));
    };
    let pool = query.pool.filter(|pool| !pool.is_empty());
    let total = sqlx::query_scalar::<_, i64>(
        r#"SELECT COUNT(*) FROM runners r JOIN runner_pools p ON p.id=r.pool_id
        WHERE r.deleted_at IS NULL AND (? IS NULL OR r.pool_id=?)
          AND EXISTS (SELECT 1 FROM runner_pool_installations mapped WHERE mapped.pool_id=p.id)
          AND NOT EXISTS (
            SELECT 1 FROM runner_pool_installations mapped WHERE mapped.pool_id=p.id
              AND NOT EXISTS (SELECT 1 FROM user_installations access
                WHERE access.user_id=? AND access.installation_id=mapped.installation_id)
          )"#,
    )
    .bind(&pool)
    .bind(&pool)
    .bind(&user.id)
    .fetch_one(&state.database)
    .await?;
    let (page, offset) = bounded_pagination(requested_page, total, per_page);
    let rows = sqlx::query(concat!(
        r#"SELECT r.id,r.name,r.provider,r.ci_platform,r.status,r.busy,r.ephemeral,r.os,r.architecture,r.container_id,
          r.github_runner_id,r.bitbucket_runner_uuid,r.gitlab_runner_id,r.failure_reason,r.registered_at,r.last_heartbeat_at,r.created_at,
          gc.name AS gitlab_connection_name,gc.base_url AS gitlab_base_url,gc.scope_path AS gitlab_scope_path,
          p.id AS pool_id,p.name AS pool_name,p.paused AS pool_paused,p.scope AS pool_scope,
          COALESCE(target_installation.account_login,primary_installation.account_login) AS account_login,
          CASE WHEN NOT EXISTS (
            SELECT 1 FROM runner_pool_installations mapped WHERE mapped.pool_id=p.id
              AND NOT EXISTS (SELECT 1 FROM user_installations manage
                WHERE manage.user_id=? AND manage.installation_id=mapped.installation_id
                  AND manage.permission='admin')
          ) THEN 'admin' ELSE 'read' END AS installation_permission,
          repo.full_name AS repository,wj.name AS current_job_name,wj.run_id AS current_run_id,
          fh.id AS machine_id,fh.name AS machine_name,hb.runtime_kind AS machine_runtime,hb.execution_os AS machine_os,hb.architecture AS machine_arch,
          CASE WHEN "#,
        gridops_core::keeps_an_unanswered_place!("r"),
        " THEN ",
        gridops_core::github_gives_no_answer_since!("r"),
        r#" END AS unanswered_since
        FROM runners r JOIN runner_pools p ON p.id=r.pool_id
        LEFT JOIN workload_placements wp ON wp.id=(SELECT latest.id FROM workload_placements latest
          WHERE latest.workload_id=r.id ORDER BY latest.generation DESC LIMIT 1)
        LEFT JOIN fleet_hosts fh ON fh.id=wp.host_id
        LEFT JOIN host_backends hb ON hb.id=wp.backend_id
        JOIN installations primary_installation ON primary_installation.id=p.installation_id
        LEFT JOIN repositories repo ON repo.id=r.target_repository_id
        LEFT JOIN installations target_installation ON target_installation.id=repo.installation_id
        LEFT JOIN workflow_jobs wj ON wj.id=r.current_job_id
        LEFT JOIN gitlab_connections gc ON gc.id=r.gitlab_connection_id
        WHERE r.deleted_at IS NULL AND (? IS NULL OR r.pool_id=?)
          AND EXISTS (SELECT 1 FROM runner_pool_installations mapped WHERE mapped.pool_id=p.id)
          AND NOT EXISTS (
            SELECT 1 FROM runner_pool_installations mapped WHERE mapped.pool_id=p.id
              AND NOT EXISTS (SELECT 1 FROM user_installations access
                WHERE access.user_id=? AND access.installation_id=mapped.installation_id)
          )
        ORDER BY r.created_at DESC LIMIT ? OFFSET ?"#
    ))
    .bind(&user.id)
    .bind(&pool)
    .bind(&pool)
    .bind(&user.id)
    .bind(per_page)
    .bind(offset)
    .fetch_all(&state.database)
    .await?;
    let items = rows.iter().map(|row| json!({
        "id": row.get::<String,_>("id"), "name": row.get::<String,_>("name"), "status": row.get::<String,_>("status"),
        "provider": row.get::<String,_>("provider"), "platform": row.get::<String,_>("ci_platform"), "busy": row.get::<bool,_>("busy"), "ephemeral": row.get::<bool,_>("ephemeral"), "os": row.get::<String,_>("os"),
        "architecture": row.get::<String,_>("architecture"), "containerId": row.try_get::<Option<String>,_>("container_id").ok().flatten(),
        "githubRunnerId": row.try_get::<Option<i64>,_>("github_runner_id").ok().flatten(),
        "bitbucketRunnerUuid": row.try_get::<Option<String>,_>("bitbucket_runner_uuid").ok().flatten(),
        // What the GitLab runner link is built from; null for a GitHub or Bitbucket runner or a deleted connection.
        "gitlabRunnerId": row.try_get::<Option<i64>,_>("gitlab_runner_id").ok().flatten(),
        "gitlabBaseUrl": row.try_get::<Option<String>,_>("gitlab_base_url").ok().flatten(),
        "gitlabScopePath": row.try_get::<Option<String>,_>("gitlab_scope_path").ok().flatten(),
        // The runner's destination when its pool is a GitLab pool; null for a GitHub or Bitbucket runner or a deleted connection.
        "gitlabConnectionName": row.try_get::<Option<String>,_>("gitlab_connection_name").ok().flatten(),
        "failureReason": row.try_get::<Option<String>,_>("failure_reason").ok().flatten(),
        "registeredAt": iso_optional(row.try_get::<Option<i64>,_>("registered_at").ok().flatten()),
        "lastHeartbeatAt": iso_optional(row.try_get::<Option<i64>,_>("last_heartbeat_at").ok().flatten()), "createdAt": iso(row.get::<i64,_>("created_at")),
        "poolId": row.get::<String,_>("pool_id"), "poolName": row.get::<String,_>("pool_name"), "poolPaused": row.get::<bool,_>("pool_paused"),
        // The scope of the runner's pool: which platform's registry entry says where the runner registers.
        "poolScope": row.get::<String,_>("pool_scope"),
        "accountLogin": row.get::<String,_>("account_login"), "repository": row.try_get::<Option<String>,_>("repository").ok().flatten(),
        "currentJobName": row.try_get::<Option<String>,_>("current_job_name").ok().flatten(), "currentRunId": row.try_get::<Option<i64>,_>("current_run_id").ok().flatten(),
        "machine": machine_json(row),
        // The runner keeps a place GitHub gives no answer about, and since when it is marked so (#448).
        "unansweredPlaceHeld": row.get::<Option<i64>,_>("unanswered_since").is_some(), "unansweredSince": iso_optional(row.get("unanswered_since")),
        "canManage": user.role == "admin" || row.get::<String,_>("installation_permission") == "admin",
    })).collect::<Vec<_>>();
    Ok(paginated_page(&items, total, page, per_page))
}

pub async fn workflow_runs(
    State(state): State<AppState>,
    Query(query): Query<PaginationQuery>,
    OptionalAuth(user): OptionalAuth,
) -> ApiResult<Json<Value>> {
    let (requested_page, per_page) = pagination(query.page, query.per_page);
    let Some(user) = user else {
        return Ok(empty_paginated_page(requested_page, per_page));
    };
    let total = sqlx::query_scalar::<_, i64>(
        r#"SELECT COUNT(*) FROM workflow_runs wr
        JOIN repositories repo ON repo.id=wr.repository_id
        JOIN user_installations ui ON ui.installation_id=repo.installation_id AND ui.user_id=?"#,
    )
    .bind(&user.id)
    .fetch_one(&state.database)
    .await?;
    let (page, offset) = bounded_pagination(requested_page, total, per_page);
    let rows = sqlx::query(concat!(
        "SELECT wr.id,wr.workflow_name,wr.run_number,wr.run_attempt,wr.event,",
        run_status!(),
        " AS status,",
        waiting_jobs!(),
        r#" AS waiting_jobs,
          wr.conclusion,wr.head_branch,wr.head_sha,wr.actor_login,wr.html_url,wr.started_at,
          wr.completed_at,wr.github_created_at,repo.full_name,ui.permission AS installation_permission,
          COUNT(wj.id) AS job_count,COUNT(CASE WHEN wj.status='in_progress' THEN 1 END) AS active_jobs,
          COUNT(CASE WHEN wj.conclusion='failure' THEN 1 END) AS failed_jobs,
          EXISTS (SELECT 1 FROM runner_pool_priority_repositories flagged
            WHERE flagged.repository_id=repo.id) AS prioritised
        FROM workflow_runs wr JOIN repositories repo ON repo.id=wr.repository_id
        JOIN user_installations ui ON ui.installation_id=repo.installation_id AND ui.user_id=?
        LEFT JOIN workflow_jobs wj ON wj.run_id=wr.id GROUP BY wr.id
        ORDER BY wr.github_created_at DESC LIMIT ? OFFSET ?"#,
    ))
    .bind(&user.id)
    .bind(per_page)
    .bind(offset)
    .fetch_all(&state.database)
    .await?;
    let mut runs_on = run_platforms(
        &state,
        &rows
            .iter()
            .map(|row| row.get::<i64, _>("id"))
            .collect::<Vec<_>>(),
    )
    .await?;
    let items = rows
        .iter()
        .map(|row| {
            let mut item = workflow_run_json(row, user.role == "admin");
            item["runsOn"] =
                Value::Array(runs_on.remove(&row.get::<i64, _>("id")).unwrap_or_default());
            item
        })
        .collect::<Vec<_>>();
    Ok(paginated_page(&items, total, page, per_page))
}

/// Where each run's jobs ran: a fleet machine, the control host or GitHub's own runners.
async fn run_platforms(state: &AppState, run_ids: &[i64]) -> ApiResult<HashMap<i64, Vec<Value>>> {
    let mut platforms = HashMap::<i64, Vec<Value>>::new();
    if run_ids.is_empty() {
        return Ok(platforms);
    }
    let rows = sqlx::query(
        r#"SELECT DISTINCT wj.run_id,r.id IS NOT NULL AS gridops,
          COALESCE(wj.runner_group_name,'')='GitHub Actions' AS github_hosted,fh.id AS machine_id,fh.name AS machine_name,
          hb.runtime_kind AS runtime,COALESCE(hb.execution_os,lower(r.os)) AS os,
          COALESCE(hb.architecture,lower(r.architecture)) AS architecture
        FROM workflow_jobs wj
        LEFT JOIN runners r ON r.id=(SELECT named.id FROM runners named WHERE named.name=wj.runner_name
          ORDER BY named.created_at DESC LIMIT 1)
        LEFT JOIN workload_placements wp ON wp.id=(SELECT latest.id FROM workload_placements latest
          WHERE latest.workload_id=r.id ORDER BY latest.generation DESC LIMIT 1)
        LEFT JOIN fleet_hosts fh ON fh.id=wp.host_id
        LEFT JOIN host_backends hb ON hb.id=wp.backend_id
        WHERE wj.run_id IN (SELECT value FROM json_each(?)) AND COALESCE(wj.runner_name,'')<>''
        ORDER BY wj.run_id,fh.name,os,architecture"#,
    )
    .bind(json!(run_ids).to_string())
    .fetch_all(&state.database)
    .await?;
    for row in rows {
        let gridops = row.get::<bool, _>("gridops");
        let machine_id = row.get::<Option<String>, _>("machine_id");
        let kind = match (gridops, &machine_id) {
            (false, _) if row.get::<bool, _>("github_hosted") => "github",
            (false, _) => "external",
            (true, Some(_)) => "machine",
            (true, None) => "host",
        };
        platforms.entry(row.get("run_id")).or_default().push(json!({
            "kind": kind,
            "machine": machine_id.map(|id| json!({"id": id, "name": row.get::<Option<String>, _>("machine_name")})),
            "runtime": row.get::<Option<String>, _>("runtime"),
            "os": if gridops { row.get::<Option<String>, _>("os") } else { None },
            "architecture": if gridops { row.get::<Option<String>, _>("architecture") } else { None },
        }));
    }
    Ok(platforms)
}

pub async fn workflow_run(
    State(state): State<AppState>,
    Path(run_id): Path<i64>,
    user: AuthUser,
) -> ApiResult<Json<Value>> {
    let run = sqlx::query(concat!(
        "SELECT wr.id,wr.workflow_name,wr.run_number,wr.run_attempt,wr.event,",
        run_status!(),
        " AS status,",
        waiting_jobs!(),
        r#" AS waiting_jobs,
          wr.conclusion,wr.head_branch,wr.head_sha,wr.actor_login,wr.html_url,wr.started_at,
          wr.completed_at,wr.github_created_at,repo.id AS repository_id,repo.installation_id,
          repo.full_name,ui.permission AS installation_permission
        FROM workflow_runs wr JOIN repositories repo ON repo.id=wr.repository_id
        JOIN user_installations ui ON ui.installation_id=repo.installation_id
        WHERE wr.id=? AND ui.user_id=?"#,
    ))
    .bind(run_id)
    .bind(&user.id)
    .fetch_optional(&state.database)
    .await?
    .ok_or_else(|| {
        ApiError::NotFound("Workflow run does not exist or is not accessible.".into())
    })?;
    let jobs = sqlx::query(
        r#"SELECT wj.id,wj.name,wj.status,wj.conclusion,wj.runner_name,wj.runner_group_name,
          wj.labels,wj.html_url,wj.started_at,wj.completed_at,
          (SELECT r.id FROM runners r WHERE r.current_job_id=wj.id AND r.deleted_at IS NULL
            ORDER BY r.updated_at DESC LIMIT 1) AS live_runner_id,
          (SELECT ls.id FROM log_streams ls WHERE ls.job_id=wj.id AND ls.complete=1
            ORDER BY ls.created_at DESC LIMIT 1) AS archived_log_id,
          fh.id AS machine_id,fh.name AS machine_name,hb.runtime_kind AS machine_runtime,hb.execution_os AS machine_os,hb.architecture AS machine_arch
          FROM workflow_jobs wj
          LEFT JOIN workload_placements wp ON wp.id=(SELECT latest.id FROM workload_placements latest
            JOIN runners r ON r.id=latest.workload_id
            WHERE r.name=wj.runner_name
            ORDER BY r.created_at DESC,latest.generation DESC LIMIT 1)
          LEFT JOIN fleet_hosts fh ON fh.id=wp.host_id
          LEFT JOIN host_backends hb ON hb.id=wp.backend_id
          WHERE wj.run_id=? ORDER BY wj.created_at"#,
    )
    .bind(run_id)
    .fetch_all(&state.database)
    .await?;
    // A job GitHub still lists as queued in a finished run never starts, and
    // no pool counts it, so it gets no diagnosis.
    let diagnosed = run.get::<String, _>("status") != "completed";
    let waiting = if diagnosed
        && jobs
            .iter()
            .any(|row| row.get::<String, _>("status") == "queued")
    {
        // The rule the Overview and the scaler use for which pool runs a job.
        gridops_core::waiting_job_pools(&state.database)
            .await?
            .into_iter()
            .map(|job| (job.job_id, job))
            .collect::<HashMap<_, _>>()
    } else {
        HashMap::new()
    };
    let mut job_items = Vec::with_capacity(jobs.len());
    for row in &jobs {
        let status = row.get::<String, _>("status");
        let labels = json_array(row.get::<&str, _>("labels"));
        let diagnosis = if diagnosed && status == "queued" {
            Some(
                diagnose_queued_job(
                    &state,
                    &user,
                    run.get::<i64, _>("repository_id"),
                    run.get::<i64, _>("installation_id"),
                    // A label of this run stands for the pool label in it.
                    &gridops_core::per_run::requested_labels(&labels, run.get("id")),
                    waiting.get(&row.get::<i64, _>("id")),
                )
                .await?,
            )
        } else {
            None
        };
        job_items.push(json!({
            "id": row.get::<i64,_>("id"), "name": row.get::<String,_>("name"), "status": status,
            "conclusion": row.try_get::<Option<String>,_>("conclusion").ok().flatten(), "runnerName": row.try_get::<Option<String>,_>("runner_name").ok().flatten(),
            "runnerGroupName": row.try_get::<Option<String>,_>("runner_group_name").ok().flatten(), "labels": labels,
            "htmlUrl": row.get::<String,_>("html_url"), "startedAt": iso_optional(row.try_get::<Option<i64>,_>("started_at").ok().flatten()),
            "completedAt": iso_optional(row.try_get::<Option<i64>,_>("completed_at").ok().flatten()),
            "liveRunnerId": row.try_get::<Option<String>,_>("live_runner_id").ok().flatten(),
            "archivedLogId": row.try_get::<Option<String>,_>("archived_log_id").ok().flatten(),
            "machine": machine_json(row),
            "diagnosis": diagnosis,
        }));
    }
    Ok(Json(json!({
        "id": run.get::<i64,_>("id"), "workflowName": run.get::<String,_>("workflow_name"), "runNumber": run.get::<i64,_>("run_number"),
        "runAttempt": run.get::<i64,_>("run_attempt"), "event": run.get::<String,_>("event"), "status": run.get::<String,_>("status"),
        "conclusion": run.try_get::<Option<String>,_>("conclusion").ok().flatten(), "headBranch": run.try_get::<Option<String>,_>("head_branch").ok().flatten(),
        "headSha": run.get::<String,_>("head_sha"), "actorLogin": run.try_get::<Option<String>,_>("actor_login").ok().flatten(),
        "htmlUrl": run.get::<String,_>("html_url"), "startedAt": iso_optional(run.try_get::<Option<i64>,_>("started_at").ok().flatten()),
        "completedAt": iso_optional(run.try_get::<Option<i64>,_>("completed_at").ok().flatten()), "createdAt": iso(run.get::<i64,_>("github_created_at")),
        "repository": run.get::<String,_>("full_name"), "waitingJobs": run.get::<i64,_>("waiting_jobs"), "jobs": job_items,
        "canManage": user.role == "admin" || run.get::<String,_>("installation_permission") == "admin",
    })))
}

pub async fn webhook_deliveries(
    State(state): State<AppState>,
    Query(query): Query<PaginationQuery>,
    OptionalAuth(user): OptionalAuth,
) -> ApiResult<Json<Value>> {
    let (requested_page, per_page) = pagination(query.page, query.per_page);
    let Some(user) = user else {
        return Ok(empty_paginated_page(requested_page, per_page));
    };
    let total = sqlx::query_scalar::<_, i64>(
        r#"SELECT COUNT(*) FROM webhook_deliveries wd
        WHERE wd.installation_id IS NULL OR EXISTS (SELECT 1 FROM user_installations ui
          WHERE ui.installation_id=wd.installation_id AND ui.user_id=?)"#,
    )
    .bind(&user.id)
    .fetch_one(&state.database)
    .await?;
    // Scoped the same way as `total`, but counting failed deliveries across all history
    // (not just the current page) so the "dismiss all failed" action can tell whether there
    // is anything to dismiss even when none of them land on the first page of recent items.
    let failed_total = sqlx::query_scalar::<_, i64>(
        r#"SELECT COUNT(*) FROM webhook_deliveries wd
        WHERE wd.status='failed' AND (wd.installation_id IS NULL OR EXISTS (SELECT 1 FROM user_installations ui
          WHERE ui.installation_id=wd.installation_id AND ui.user_id=?))"#,
    )
    .bind(&user.id)
    .fetch_one(&state.database)
    .await?;
    let (page, offset) = bounded_pagination(requested_page, total, per_page);
    let rows = sqlx::query(
        r#"SELECT wd.id,wd.event,wd.action,wd.installation_id,wd.repository_id,
          wd.signature_valid,wd.status,wd.error,wd.received_at,wd.processed_at,
          wd.payload IS NOT NULL AS has_payload,
          CASE WHEN wd.installation_id IS NULL THEN ?='admin' ELSE EXISTS (
            SELECT 1 FROM user_installations manage WHERE manage.installation_id=wd.installation_id
              AND manage.user_id=? AND (manage.permission='admin' OR ?='admin')
          ) END AS can_retry,
          i.account_login,repo.full_name FROM webhook_deliveries wd
        LEFT JOIN installations i ON i.id=wd.installation_id LEFT JOIN repositories repo ON repo.id=wd.repository_id
        WHERE wd.installation_id IS NULL OR EXISTS (SELECT 1 FROM user_installations ui
          WHERE ui.installation_id=wd.installation_id AND ui.user_id=?)
        ORDER BY wd.received_at DESC LIMIT ? OFFSET ?"#,
    )
    .bind(&user.role)
    .bind(&user.id)
    .bind(&user.role)
    .bind(&user.id)
    .bind(per_page)
    .bind(offset)
    .fetch_all(&state.database)
    .await?;
    let items = rows.iter().map(|row| json!({
        "id": row.get::<String,_>("id"), "event": row.get::<String,_>("event"), "action": row.try_get::<Option<String>,_>("action").ok().flatten(),
        "installationId": row.try_get::<Option<i64>,_>("installation_id").ok().flatten(), "repositoryId": row.try_get::<Option<i64>,_>("repository_id").ok().flatten(),
        "signatureValid": row.get::<bool,_>("signature_valid"), "status": row.get::<String,_>("status"), "error": row.try_get::<Option<String>,_>("error").ok().flatten(),
        "receivedAt": iso(row.get::<i64,_>("received_at")), "processedAt": iso_optional(row.try_get::<Option<i64>,_>("processed_at").ok().flatten()),
        "accountLogin": row.try_get::<Option<String>,_>("account_login").ok().flatten(), "repository": row.try_get::<Option<String>,_>("full_name").ok().flatten(),
        "canRetry": row.get::<bool,_>("can_retry"), "hasPayload": row.get::<bool,_>("has_payload"),
    })).collect::<Vec<_>>();
    let mut page_json = paginated_page(&items, total, page, per_page).0;
    page_json["failedTotal"] = json!(failed_total);
    Ok(Json(page_json))
}

pub async fn webhook_delivery(
    State(state): State<AppState>,
    Path(delivery_id): Path<String>,
    user: AuthUser,
) -> ApiResult<Json<Value>> {
    let row = sqlx::query(
        r#"SELECT wd.id,wd.event,wd.payload FROM webhook_deliveries wd
        WHERE wd.id=? AND (
          (wd.installation_id IS NULL AND ?='admin') OR EXISTS (
            SELECT 1 FROM user_installations ui
            WHERE ui.installation_id=wd.installation_id AND ui.user_id=?
          )
        )"#,
    )
    .bind(&delivery_id)
    .bind(&user.role)
    .bind(&user.id)
    .fetch_optional(&state.database)
    .await?
    .ok_or_else(|| {
        ApiError::NotFound("Webhook delivery does not exist or is not accessible.".into())
    })?;
    let stored = row.try_get::<Option<String>, _>("payload")?;
    let payload = stored
        .as_deref()
        .map(serde_json::from_str::<Value>)
        .transpose()
        .map_err(|_| ApiError::Internal(anyhow::anyhow!("stored webhook payload is invalid")))?;
    Ok(Json(json!({
        "id": row.get::<String, _>("id"),
        "event": row.get::<String, _>("event"),
        "payload": payload,
        "payloadBytes": stored.as_ref().map_or(0, String::len),
    })))
}

pub async fn audit_events(
    State(state): State<AppState>,
    Query(query): Query<PaginationQuery>,
    OptionalAuth(user): OptionalAuth,
) -> ApiResult<Json<Value>> {
    let (requested_page, per_page) = pagination(query.page, query.per_page);
    let Some(user) = user else {
        return Ok(empty_paginated_page(requested_page, per_page));
    };
    let total = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM audit_events WHERE actor_user_id=? OR actor_label='system'",
    )
    .bind(&user.id)
    .fetch_one(&state.database)
    .await?;
    let (page, offset) = bounded_pagination(requested_page, total, per_page);
    let rows = sqlx::query(
        r#"SELECT id,actor_label,action,target_type,target_id,metadata,ip_address,created_at
        FROM audit_events WHERE actor_user_id=? OR actor_label='system'
        ORDER BY created_at DESC LIMIT ? OFFSET ?"#,
    )
    .bind(&user.id)
    .bind(per_page)
    .bind(offset)
    .fetch_all(&state.database)
    .await?;
    let items = rows.iter().map(|row| json!({
        "id": row.get::<String,_>("id"), "actorLabel": row.get::<String,_>("actor_label"), "action": row.get::<String,_>("action"),
        "targetType": row.get::<String,_>("target_type"), "targetId": row.try_get::<Option<String>,_>("target_id").ok().flatten(),
        "metadata": row.get::<String,_>("metadata"), "ipAddress": row.try_get::<Option<String>,_>("ip_address").ok().flatten(),
        "createdAt": iso(row.get::<i64,_>("created_at")),
    })).collect::<Vec<_>>();
    Ok(paginated_page(&items, total, page, per_page))
}

/// The enrolled machine a fleet runner was placed on, or null for runners
/// `GridOps` started itself.
fn machine_json(row: &sqlx::sqlite::SqliteRow) -> Value {
    match row
        .try_get::<Option<String>, _>("machine_id")
        .ok()
        .flatten()
    {
        Some(id) => json!({
            "id": id,
            "name": row.try_get::<Option<String>, _>("machine_name").ok().flatten(),
            "runtime": row.try_get::<Option<String>, _>("machine_runtime").ok().flatten(),
            "os": row.try_get::<Option<String>, _>("machine_os").ok().flatten(),
            "architecture": row.try_get::<Option<String>, _>("machine_arch").ok().flatten(),
        }),
        None => Value::Null,
    }
}

pub async fn log_targets(
    State(state): State<AppState>,
    Query(query): Query<LogTargetsQuery>,
    OptionalAuth(user): OptionalAuth,
) -> ApiResult<Json<Value>> {
    let (requested_page, per_page) = pagination(query.page, query.per_page);
    let Some(user) = user else {
        return Ok(empty_paginated_page(requested_page, per_page));
    };
    let total = sqlx::query_scalar::<_, i64>(
        r#"SELECT
          (SELECT COUNT(*) FROM runners r
            JOIN runner_pools p ON p.id=r.pool_id
            JOIN workflow_jobs job ON job.id=COALESCE(r.current_job_id,r.last_job_id)
            WHERE r.deleted_at IS NULL AND r.container_id IS NOT NULL
              AND EXISTS (SELECT 1 FROM runner_pool_installations mapped WHERE mapped.pool_id=p.id)
              AND NOT EXISTS (
                SELECT 1 FROM runner_pool_installations mapped WHERE mapped.pool_id=p.id
                  AND NOT EXISTS (SELECT 1 FROM user_installations access
                    WHERE access.user_id=? AND access.installation_id=mapped.installation_id)
              ))
          +
          (SELECT COUNT(*) FROM log_streams ls JOIN user_installations ui
            ON ui.installation_id=ls.installation_id AND ui.user_id=?
            WHERE ls.complete=1 AND ls.job_id IS NOT NULL)"#,
    )
    .bind(&user.id)
    .bind(&user.id)
    .fetch_one(&state.database)
    .await?;
    let (page, offset) = bounded_pagination(requested_page, total, per_page);
    let rows = sqlx::query(
        r#"SELECT targets.id,targets.runner_id,targets.name,targets.status,targets.busy,
          targets.container_id,targets.updated_at,targets.pool_name,targets.repository,targets.kind,
          targets.size_bytes,targets.job_id,targets.run_id,targets.job_name,targets.job_status,
          targets.job_conclusion,targets.run_number,targets.workflow_name,
          fh.id AS machine_id,fh.name AS machine_name,hb.runtime_kind AS machine_runtime,hb.execution_os AS machine_os,hb.architecture AS machine_arch
        FROM (
          SELECT r.id,CAST(NULL AS TEXT) AS runner_id,r.name,r.status,r.busy,r.container_id,
            r.updated_at,p.name AS pool_name,repo.full_name AS repository,'live' AS kind,
            CAST(NULL AS INTEGER) AS size_bytes,job.id AS job_id,job.run_id,job.name AS job_name,
            job.status AS job_status,job.conclusion AS job_conclusion,run.run_number,run.workflow_name
          FROM runners r JOIN runner_pools p ON p.id=r.pool_id
          JOIN workflow_jobs job ON job.id=COALESCE(r.current_job_id,r.last_job_id)
          JOIN workflow_runs run ON run.id=job.run_id
          JOIN repositories repo ON repo.id=run.repository_id
          WHERE r.deleted_at IS NULL AND r.container_id IS NOT NULL
            AND EXISTS (SELECT 1 FROM runner_pool_installations mapped WHERE mapped.pool_id=p.id)
            AND NOT EXISTS (
              SELECT 1 FROM runner_pool_installations mapped WHERE mapped.pool_id=p.id
                AND NOT EXISTS (SELECT 1 FROM user_installations access
                  WHERE access.user_id=? AND access.installation_id=mapped.installation_id)
            )
          UNION ALL
          SELECT ls.id,ls.runner_id,COALESCE(ls.runner_name,'Archived runner'),'archived',0,NULL,
            ls.created_at,COALESCE(ls.pool_name,'Deleted pool'),COALESCE(repo.full_name,ls.repository),
            'archive',ls.size_bytes,job.id,job.run_id,job.name,job.status,job.conclusion,
            run.run_number,run.workflow_name
          FROM log_streams ls JOIN user_installations ui
            ON ui.installation_id=ls.installation_id AND ui.user_id=?
          JOIN workflow_jobs job ON job.id=ls.job_id
          JOIN workflow_runs run ON run.id=job.run_id
          JOIN repositories repo ON repo.id=run.repository_id
          WHERE ls.complete=1 AND ls.job_id IS NOT NULL
        ) targets
        LEFT JOIN workload_placements wp ON wp.id=(SELECT latest.id FROM workload_placements latest
          WHERE latest.workload_id=COALESCE(targets.runner_id,targets.id) ORDER BY latest.generation DESC LIMIT 1)
        LEFT JOIN fleet_hosts fh ON fh.id=wp.host_id
        LEFT JOIN host_backends hb ON hb.id=wp.backend_id
        ORDER BY
          CASE WHEN targets.id=? OR targets.runner_id=? THEN 0 ELSE 1 END,
          CASE targets.kind WHEN 'live' THEN 0 ELSE 1 END,targets.busy DESC,targets.updated_at DESC
        LIMIT ? OFFSET ?"#,
    )
    .bind(&user.id)
    .bind(&user.id)
    .bind(query.target.as_deref())
    .bind(query.target.as_deref())
    .bind(per_page)
    .bind(offset)
    .fetch_all(&state.database)
    .await?;
    let items = rows.iter().map(|row| json!({
        "id": row.get::<String,_>("id"), "runnerId": row.try_get::<Option<String>,_>("runner_id").ok().flatten(),
        "name": row.get::<String,_>("name"), "status": row.get::<String,_>("status"),
        "busy": row.get::<bool,_>("busy"), "containerId": row.try_get::<Option<String>,_>("container_id").ok().flatten(),
        "updatedAt": iso(row.get::<i64,_>("updated_at")), "poolName": row.get::<String,_>("pool_name"),
        "repository": row.try_get::<Option<String>,_>("repository").ok().flatten(),
        "sizeBytes": row.try_get::<Option<i64>,_>("size_bytes").ok().flatten(), "kind": row.get::<String,_>("kind"),
        "jobId": row.get::<i64,_>("job_id"), "runId": row.get::<i64,_>("run_id"),
        "jobName": row.get::<String,_>("job_name"), "jobStatus": row.get::<String,_>("job_status"),
        "jobConclusion": row.try_get::<Option<String>,_>("job_conclusion").ok().flatten(),
        "runNumber": row.get::<i64,_>("run_number"), "workflowName": row.get::<String,_>("workflow_name"),
        "machine": machine_json(row),
    })).collect::<Vec<_>>();
    Ok(paginated_page(&items, total, page, per_page))
}

pub async fn runner_pool_options(
    State(state): State<AppState>,
    OptionalPoolUser(user, ..): OptionalPoolUser<PoolsRead>,
) -> ApiResult<Json<Value>> {
    let Some(user) = user else {
        return Ok(Json(
            json!({ "authenticated": false, "installations": [], "repositories": [], "runnerGroups": [], "bitbucketConnections": [], "installUrl": null, "defaults": null }),
        ));
    };
    let installation_access = available_installations(&state, &user, true).await?;
    let installations = installation_access
        .iter()
        .map(|installation| {
            json!({
                "id": installation.id, "accountLogin": installation.account_login,
                "accountType": installation.account_type,
            })
        })
        .collect::<Vec<_>>();
    let app_slug = state.github_app_slug().await.map_err(ApiError::Internal)?;
    let bitbucket_connections = sqlx::query(
        "SELECT id,name,workspace,workspace_uuid FROM bitbucket_connections ORDER BY lower(name),id",
    )
    .fetch_all(&state.database)
    .await?
    .into_iter()
    .map(|row| {
        json!({
            "id": row.get::<String,_>("id"),
            "name": row.get::<String,_>("name"),
            "workspace": row.get::<String,_>("workspace"),
            "workspaceUuid": row.get::<String,_>("workspace_uuid"),
        })
    })
    .collect::<Vec<_>>();
    let gitlab_connections = gitlab::gitlab_connection_options(&state).await?;
    let runner_host = manager_resource_capacity(&state).await;
    Ok(Json(json!({
        "authenticated": true, "installations": installations, "repositories": [], "runnerGroups": [], "bitbucketConnections": bitbucket_connections,
        "gitlabConnections": gitlab_connections,
        "installUrl": format!("https://github.com/apps/{app_slug}/installations/new"),
        "builtinRunnerHostEnabled": builtin_host_enabled(&state).await,
        "defaults": runner_pool_defaults(state.config.runner_image(), &runner_host)
    })))
}

pub async fn runner_pool_repository_options(
    State(state): State<AppState>,
    PoolUser(user, ..): PoolUser<PoolsRead>,
) -> ApiResult<Json<Value>> {
    let (_, mut available) = available_repositories(&state, &user, true).await?;
    available.retain(|item| !item.repository.archived);
    available.sort_by(|left, right| {
        left.repository
            .full_name
            .to_lowercase()
            .cmp(&right.repository.full_name.to_lowercase())
    });
    let items = available
        .into_iter()
        .map(|item| {
            json!({
                "id": item.repository.id,
                "installationId": item.installation.id,
                "accountLogin": item.installation.account_login,
                "accountType": item.installation.account_type,
                "fullName": item.repository.full_name,
                "private": item.repository.private,
            })
        })
        .collect::<Vec<_>>();
    Ok(Json(json!({ "items": items })))
}

pub async fn installation_repositories(
    State(state): State<AppState>,
    Path(installation_id): Path<i64>,
    PoolUser(user, ..): PoolUser<PoolsRead>,
) -> ApiResult<Json<Value>> {
    assert_installation_admin(&state, &user, installation_id).await?;
    let installation = available_installations(&state, &user, true)
        .await?
        .into_iter()
        .find(|installation| installation.id == installation_id)
        .ok_or_else(|| ApiError::NotFound("GitHub installation does not exist.".into()))?;
    let mut repositories =
        available_repositories_for_installation(&state, &user, &installation).await?;
    repositories.retain(|repository| !repository.archived);
    repositories.sort_by(|left, right| {
        left.full_name
            .to_lowercase()
            .cmp(&right.full_name.to_lowercase())
    });
    let items = repositories
        .into_iter()
        .map(|repository| {
            json!({
                "id": repository.id,
                "installationId": installation.id,
                "accountLogin": installation.account_login,
                "accountType": installation.account_type,
                "fullName": repository.full_name,
                "private": repository.private,
            })
        })
        .collect::<Vec<_>>();
    Ok(Json(json!({ "items": items })))
}

pub async fn installation_runner_groups(
    State(state): State<AppState>,
    Path(installation_id): Path<i64>,
    PoolUser(user, ..): PoolUser<PoolsRead>,
) -> ApiResult<Json<Value>> {
    assert_installation_admin(&state, &user, installation_id).await?;
    let installation = sqlx::query(
        "SELECT account_login,account_type FROM installations WHERE id=? AND suspended_at IS NULL",
    )
    .bind(installation_id)
    .fetch_optional(&state.database)
    .await?
    .ok_or_else(|| ApiError::NotFound("GitHub installation does not exist.".into()))?;
    let account_login = installation.get::<String, _>("account_login");
    let account_type = installation.get::<String, _>("account_type");
    if account_type != "Organization" {
        return Ok(Json(json!({ "items": [] })));
    }

    let token = control_token(&state, &user.id, installation_id).await?;
    let groups = state
        .github
        .runner_groups(&account_login, &token)
        .await
        .map_err(ApiError::Internal)?;
    let items = groups
        .into_iter()
        .map(|group| {
            json!({
                "id": group.id,
                "name": group.name,
                "visibility": group.visibility,
                "isDefault": group.is_default,
            })
        })
        .collect::<Vec<_>>();
    Ok(Json(json!({ "items": items })))
}

pub async fn create_runner_pool(
    State(state): State<AppState>,
    PoolWriteUser(user, ..): PoolWriteUser<PoolsManage>,
    Json(input): Json<CreateRunnerPool>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    input.validate().map_err(ApiError::BadRequest)?;
    let bitbucket_connections =
        selected_bitbucket_connections(&state, &user, &input.bitbucket_connection_ids).await?;
    let gitlab_connections =
        gitlab::selected_gitlab_connections(&state, &user, &input.gitlab_connection_ids).await?;
    let repository_ids = input.selected_repository_ids();
    let selected = if input.scope == "repository" {
        selected_available_repositories(&state, &user, &repository_ids).await?
    } else {
        assert_installation_admin(&state, &user, input.installation_id).await?;
        Vec::new()
    };
    for item in &selected {
        upsert_repository(&state, item.installation.id, &item.repository).await?;
    }
    let primary_installation_id = selected
        .first()
        .map_or(input.installation_id, |item| item.installation.id);
    let pool_id = uuid::Uuid::new_v4().to_string();
    let labels = normalized_pool_labels(&input.name, &input.labels)?;
    if !bitbucket_connections.is_empty() {
        bitbucket_runner_labels(&input.name, &labels)?;
    }
    let providers = input.selected_providers();
    let primary_provider = providers
        .first()
        .cloned()
        .ok_or_else(|| ApiError::BadRequest("Choose at least one runner provider.".into()))?;
    let encoded_providers =
        serde_json::to_string(&providers).map_err(|error| ApiError::Internal(error.into()))?;
    let docker_image = input.selected_docker_image();
    let tart_image = input.selected_tart_image();
    let macos_runtime = input.selected_macos_runtime();
    let primary_image = if primary_provider == "tart" {
        &tart_image
    } else {
        &docker_image
    };
    // Only GitHub organization pools use a runner group.
    let runner_group_id = if matches!(input.scope.as_str(), "repository" | "gitlab") {
        1
    } else {
        input.runner_group_id
    };
    let run_untagged = input.scope == "gitlab" && input.run_untagged;
    let now = now_millis();
    let mut transaction = state.database.begin().await?;
    let result = sqlx::query(
        r#"INSERT INTO runner_pools (
          id,installation_id,repository_id,name,scope,mode,provider,providers,labels,image,docker_image,tart_image,macos_runtime,desired_count,min_count,
          max_count,cpu_limit,memory_limit_mb,ephemeral,paused,state,created_by,created_at,updated_at,
          runner_group_id,autoscaling_enabled,queue_scale_factor,idle_timeout_minutes,run_untagged,
          choose_first,choose_last,per_run_runners
        ) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,0,'active',?,?,?,?,?,?,?,?,?,?,?)"#,
    )
    .bind(&pool_id).bind(primary_installation_id).bind(repository_ids.first().copied()).bind(&input.name)
    .bind(&input.scope).bind(&input.mode).bind(&primary_provider).bind(&encoded_providers)
    .bind(serde_json::to_string(&labels).map_err(|error| ApiError::Internal(error.into()))?)
    .bind(primary_image).bind(&docker_image).bind(&tart_image).bind(&macos_runtime)
    .bind(input.desired_count).bind(input.min_count).bind(input.max_count).bind(input.cpu_limit)
    .bind(input.memory_limit_mb).bind(input.mode == "ephemeral").bind(&user.id).bind(now).bind(now)
    .bind(runner_group_id).bind(input.autoscaling_enabled).bind(input.queue_scale_factor).bind(input.idle_timeout_minutes)
    .bind(run_untagged).bind(input.choose_first).bind(input.choose_last)
    .bind(input.per_run_runners)
    .execute(&mut *transaction).await;
    if let Err(sqlx::Error::Database(error)) = &result
        && error.is_unique_violation()
    {
        return Err(ApiError::Conflict(
            "A runner pool with this name already exists for the installation.".into(),
        ));
    }
    result?;
    for (position, repository_id) in repository_ids.iter().enumerate() {
        sqlx::query(
            "INSERT INTO runner_pool_repositories (pool_id,repository_id,created_at) VALUES (?,?,?)",
        )
        .bind(&pool_id)
        .bind(repository_id)
        .bind(now.saturating_add(i64::try_from(position).unwrap_or(i64::MAX)))
        .execute(&mut *transaction)
        .await?;
    }
    for (position, connection_id) in bitbucket_connections.iter().enumerate() {
        sqlx::query(
            "INSERT INTO runner_pool_bitbucket_connections (pool_id,connection_id,created_at) VALUES (?,?,?)",
        )
        .bind(&pool_id)
        .bind(connection_id)
        .bind(now.saturating_add(i64::try_from(position).unwrap_or(i64::MAX)))
        .execute(&mut *transaction)
        .await?;
    }
    for (position, connection_id) in gitlab_connections.iter().enumerate() {
        sqlx::query(
            "INSERT INTO runner_pool_gitlab_connections (pool_id,connection_id,created_at) VALUES (?,?,?)",
        )
        .bind(&pool_id)
        .bind(connection_id)
        .bind(now.saturating_add(i64::try_from(position).unwrap_or(i64::MAX)))
        .execute(&mut *transaction)
        .await?;
    }
    transaction.commit().await?;
    audit(
        &state,
        &user,
        "runner_pool.created",
        "runner_pool",
        Some(&pool_id),
        json!({ "name": input.name, "scope": input.scope, "providers": providers, "repositoryIds": repository_ids, "bitbucketConnectionIds": bitbucket_connections, "gitlabConnectionIds": gitlab_connections, "runUntagged": run_untagged, "chooseFirst": input.choose_first, "chooseLast": input.choose_last, "perRunRunners": input.per_run_runners, "desiredCount": input.desired_count }),
    )
    .await?;
    // A new pool has no fleet execution yet. With the built-in host off it
    // has nowhere to run until it gets some, so start nothing and say so.
    gridops_core::builtin_host::sync_pool_states(&state.database)
        .await
        .map_err(ApiError::Internal)?;
    let blocked = gridops_core::builtin_host::pool_blocked(&state.database, &pool_id)
        .await
        .map_err(ApiError::Internal)?;
    let mut provisioned = Vec::new();
    let handed_over =
        !blocked && starts_belong_to_reconciler(&providers, !gitlab_connections.is_empty());
    for _ in 0..if blocked || handed_over {
        0
    } else {
        input.desired_count
    } {
        match provision(&state, &user, &pool_id, None).await {
            Ok(runner) => provisioned.push(runner),
            Err(error) => provisioned
                .push(json!({ "runnerId": null, "status": "failed", "error": error.to_string() })),
        }
    }
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "id": pool_id, "provisioned": provisioned, "cannotRun": cannot_run(blocked),
            "handedToReconciler": if handed_over { input.desired_count } else { 0 },
        })),
    ))
}

pub async fn runner_pool_action(
    State(state): State<AppState>,
    Path(pool_id): Path<String>,
    _same_origin: SameOrigin,
    user: AuthUser,
    Json(input): Json<PoolAction>,
) -> ApiResult<Json<Value>> {
    let pool = pool_access(&state, &user, &pool_id).await?;
    assert_pool_admin(&state, &user, &pool_id).await?;
    refuse_while_deleting(&pool)?;
    match input.action.as_str() {
        "pause" => set_pool_paused(&state, &user, &pool_id, true).await?,
        "resume" => set_pool_paused(&state, &user, &pool_id, false).await?,
        "retry" => {
            sqlx::query("UPDATE runner_pools SET provision_failure_count=0,provision_retry_at=NULL,provision_circuit_open=0,state='active',updated_at=? WHERE id=? AND state!='deleting'")
                .bind(now_millis())
                .bind(&pool_id)
                .execute(&state.database)
                .await?;
            audit(
                &state,
                &user,
                "runner_pool.provisioning_retried",
                "runner_pool",
                Some(&pool_id),
                json!({}),
            )
            .await?;
        }
        "reconcile" => return Ok(Json(reconcile_pool(&state, &user, &pool_id).await?)),
        "scale" => {
            let desired = input
                .desired_count
                .ok_or_else(|| ApiError::BadRequest("desiredCount is required.".into()))?;
            // An automatic limit can fall below the desired count (#461), which can then
            // still be lowered step by step.
            if desired < pool.min_count || desired > pool.max_count.max(pool.desired_count) {
                return Err(ApiError::BadRequest(format!(
                    "Desired capacity must be between {} and {}.",
                    pool.min_count, pool.max_count
                )));
            }
            sqlx::query("UPDATE runner_pools SET desired_count=?,updated_at=? WHERE id=?")
                .bind(desired)
                .bind(now_millis())
                .bind(&pool_id)
                .execute(&state.database)
                .await?;
            let result = reconcile_pool(&state, &user, &pool_id).await?;
            audit(
                &state,
                &user,
                "runner_pool.scaled",
                "runner_pool",
                Some(&pool_id),
                json!({ "desiredCount": desired }),
            )
            .await?;
            return Ok(Json(result));
        }
        _ => {
            return Err(ApiError::BadRequest(
                "Runner pool action is invalid.".into(),
            ));
        }
    }
    Ok(Json(json!({ "ok": true })))
}

pub async fn runner_action(
    State(state): State<AppState>,
    Path(runner_id): Path<String>,
    _same_origin: SameOrigin,
    user: AuthUser,
    Json(input): Json<RunnerAction>,
) -> ApiResult<Json<Value>> {
    let runner = runner_access(&state, &user, &runner_id).await?;
    assert_installation_admin(&state, &user, runner.installation_id).await?;
    match input.action.as_str() {
        "delete" => {
            delete_runner_resources(&state, &user, &runner, Removal::Ordered).await?;
        }
        "rebuild" => {
            // Refuse before deleting: a rebuild starts a runner on this host.
            if !builtin_host_enabled(&state).await {
                return Err(builtin_host_refusal());
            }
            delete_runner_resources(&state, &user, &runner, Removal::Ordered).await?;
            // A pool with Tart gets its replacement from the reconciler.
            let pool = pool_access(&state, &user, &runner.pool_id).await?;
            let gitlab_targets = gitlab::pool_has_gitlab_targets(&state, &runner.pool_id).await?;
            if !starts_belong_to_reconciler(&json_array(&pool.providers), gitlab_targets) {
                provision(&state, &user, &runner.pool_id, runner.target_repository_id).await?;
            }
        }
        "start" | "stop" | "pause" | "resume" | "restart" => {
            if matches!(input.action.as_str(), "start" | "resume" | "restart") {
                refuse_while_deleting(&pool_access(&state, &user, &runner.pool_id).await?)?;
                if !builtin_host_enabled(&state).await {
                    return Err(builtin_host_refusal());
                }
            }
            if runner.ephemeral && matches!(input.action.as_str(), "start" | "restart") {
                return Err(ApiError::Conflict(
                    "Ephemeral runners cannot be started or restarted; rebuild the runner instead."
                        .into(),
                ));
            }
            let container_id = runner
                .container_id
                .as_deref()
                .ok_or_else(|| ApiError::Conflict("Runner has no managed container.".into()))?;
            manager_json(
                &state,
                Method::POST,
                &format!("v1/runners/{container_id}/{}", input.action),
                None,
            )
            .await?;
            let status = match input.action.as_str() {
                "stop" => "stopped",
                "pause" => "paused",
                _ => "online",
            };
            sqlx::query(
                "UPDATE runners SET status=?,updated_at=? WHERE id=? AND deleted_at IS NULL",
            )
            .bind(status)
            .bind(now_millis())
            .bind(&runner_id)
            .execute(&state.database)
            .await?;
        }
        _ => return Err(ApiError::BadRequest("Runner action is invalid.".into())),
    }
    audit(
        &state,
        &user,
        &format!("runner.{}", input.action),
        "runner",
        Some(&runner_id),
        json!({ "poolId": runner.pool_id }),
    )
    .await?;
    Ok(Json(json!({ "ok": true })))
}

pub async fn runner_logs(
    State(state): State<AppState>,
    Path(runner_id): Path<String>,
    user: AuthUser,
) -> ApiResult<Json<Value>> {
    let runner = runner_access(&state, &user, &runner_id).await?;
    let container_id = runner
        .container_id
        .ok_or_else(|| ApiError::Conflict("Runner has no active container log stream.".into()))?;
    let logs = manager_text(&state, &format!("v1/runners/{container_id}/logs")).await?;
    Ok(Json(
        json!({ "runnerId": runner_id, "name": runner.runner_name, "logs": logs }),
    ))
}

pub async fn runner_log_stream(
    State(state): State<AppState>,
    Path(runner_id): Path<String>,
    Query(query): Query<LogStreamQuery>,
    user: AuthUser,
) -> ApiResult<Response> {
    let runner = runner_access(&state, &user, &runner_id).await?;
    let container_id = runner
        .container_id
        .ok_or_else(|| ApiError::Conflict("Runner has no active container log stream.".into()))?;
    let tail = query.tail.as_deref().unwrap_or("500");
    if tail != "0"
        && !tail
            .parse::<u32>()
            .is_ok_and(|lines| (1..=5_000).contains(&lines))
    {
        return Err(ApiError::BadRequest(
            "Log stream tail must be from 0 to 5000.".into(),
        ));
    }
    let response = manager_get(
        &state,
        &format!("v1/runners/{container_id}/logs?follow=true&tail={tail}"),
    )
    .await?;
    let stream = response
        .bytes_stream()
        .take_until(tokio::time::sleep(Duration::from_secs(25)))
        .map_err(std::io::Error::other);
    Ok((
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
            (header::CACHE_CONTROL, "private, no-store"),
            (header::HeaderName::from_static("x-accel-buffering"), "no"),
        ],
        Body::from_stream(stream),
    )
        .into_response())
}

pub async fn archived_logs(
    State(state): State<AppState>,
    Path(stream_id): Path<String>,
    user: AuthUser,
) -> ApiResult<Json<Value>> {
    let row = sqlx::query(
        r#"SELECT ls.path,ls.runner_name FROM log_streams ls
          JOIN user_installations ui ON ui.installation_id=ls.installation_id
          WHERE ls.id=? AND ui.user_id=? AND ls.complete=1"#,
    )
    .bind(&stream_id)
    .bind(&user.id)
    .fetch_optional(&state.database)
    .await?
    .ok_or_else(|| ApiError::NotFound("Archived runner log does not exist.".into()))?;
    let filename = row.get::<String, _>("path");
    let path = safe_log_path(&state, &filename)?;
    let mut file = tokio::fs::File::open(path)
        .await
        .map_err(|error| ApiError::Internal(error.into()))?;
    let size = file
        .metadata()
        .await
        .map_err(|error| ApiError::Internal(error.into()))?
        .len();
    let start = size.saturating_sub(MAX_ARCHIVED_LOG_VIEW_BYTES);
    file.seek(SeekFrom::Start(start))
        .await
        .map_err(|error| ApiError::Internal(error.into()))?;
    let mut bytes = Vec::with_capacity((size - start) as usize);
    file.read_to_end(&mut bytes)
        .await
        .map_err(|error| ApiError::Internal(error.into()))?;
    let prefix = if start > 0 {
        "[GridOps is showing the final 1 MB of this retained log.]\n"
    } else {
        ""
    };
    Ok(Json(json!({
        "streamId": stream_id,
        "name": row.try_get::<Option<String>,_>("runner_name").ok().flatten().unwrap_or_else(|| "Archived runner".into()),
        "logs": format!("{prefix}{}", String::from_utf8_lossy(&bytes)),
    })))
}

pub async fn workflow_run_action(
    State(state): State<AppState>,
    Path(run_id): Path<i64>,
    _same_origin: SameOrigin,
    user: AuthUser,
    Json(input): Json<WorkflowAction>,
) -> ApiResult<Json<Value>> {
    let run = sqlx::query(
        r#"SELECT repo.owner,repo.name,repo.installation_id FROM workflow_runs wr
        JOIN repositories repo ON repo.id=wr.repository_id JOIN user_installations ui ON ui.installation_id=repo.installation_id
        WHERE wr.id=? AND ui.user_id=?"#,
    ).bind(run_id).bind(&user.id).fetch_optional(&state.database).await?
        .ok_or_else(|| ApiError::NotFound("Workflow run does not exist or is not accessible.".into()))?;
    let endpoint = workflow_action_endpoint(&input.action)?;
    let installation_id = run.get::<i64, _>("installation_id");
    assert_installation_admin(&state, &user, installation_id).await?;
    let path = format!(
        "/repos/{}/{}/actions/runs/{run_id}/{endpoint}",
        run.get::<String, _>("owner"),
        run.get::<String, _>("name")
    );
    let github_actor = act_on_run(&state, &user, installation_id, &path).await?;
    audit(
        &state,
        &user,
        &format!("workflow_run.{}", input.action),
        "workflow_run",
        Some(&run_id.to_string()),
        json!({ "githubActor": github_actor }),
    )
    .await?;
    Ok(Json(json!({ "ok": true })))
}

/// Sends a run control as the signed-in user, so GitHub credits that person.
/// Sent with the installation token, GitHub names the App instead
/// (`canceled by @gridopsbot[bot]`), which reads as the App
/// cancelling the run on its own. Falls back to the installation token when
/// the user has no usable GitHub token or GitHub refuses theirs. Returns who
/// GitHub saw act.
async fn act_on_run(
    state: &AppState,
    user: &AuthUser,
    installation_id: i64,
    path: &str,
) -> ApiResult<&'static str> {
    if let Ok(token) = user_access_token(state, &user.id).await {
        match state
            .github
            .try_post_empty(path, &token, json!({}))
            .await
            .map_err(ApiError::Internal)?
        {
            None => return Ok("user"),
            Some((status, _)) if matches!(status.as_u16(), 401 | 403 | 404) => {
                tracing::info!(user = %user.login, %status, "GitHub refused the user's token for a run control; using the installation token");
            }
            Some((status, details)) => {
                return Err(ApiError::Internal(anyhow::anyhow!(
                    "GitHub API request failed ({status}): {}",
                    details.chars().take(500).collect::<String>()
                )));
            }
        }
    }
    let token = control_token(state, &user.id, installation_id).await?;
    state
        .github
        .post_empty(path, &token, json!({}))
        .await
        .map_err(ApiError::Internal)?;
    Ok("app")
}

pub async fn workflow_run_logs(
    State(state): State<AppState>,
    Path(run_id): Path<i64>,
    user: AuthUser,
) -> ApiResult<Response> {
    let run = sqlx::query(
        r#"SELECT repo.owner,repo.name,repo.installation_id FROM workflow_runs wr
          JOIN repositories repo ON repo.id=wr.repository_id
          JOIN user_installations ui ON ui.installation_id=repo.installation_id
          WHERE wr.id=? AND ui.user_id=?"#,
    )
    .bind(run_id)
    .bind(&user.id)
    .fetch_optional(&state.database)
    .await?
    .ok_or_else(|| {
        ApiError::NotFound("Workflow run does not exist or is not accessible.".into())
    })?;
    let owner = run.get::<String, _>("owner");
    let repository = run.get::<String, _>("name");
    let token = control_token(&state, &user.id, run.get("installation_id")).await?;
    let response = state
        .http
        .get(format!(
            "https://api.github.com/repos/{owner}/{repository}/actions/runs/{run_id}/logs"
        ))
        .bearer_auth(token)
        .header(header::ACCEPT, "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2026-03-10")
        .send()
        .await?;
    let status = response.status();
    if !status.is_success() {
        let detail = response.text().await.unwrap_or_default();
        return Err(ApiError::ServiceUnavailable(format!(
            "GitHub log download failed ({status}): {}",
            detail.chars().take(300).collect::<String>()
        )));
    }
    let stream = response.bytes_stream().map_err(std::io::Error::other);
    Ok((
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "application/zip"),
            (
                header::CONTENT_DISPOSITION,
                &format!("attachment; filename=\"{repository}-{run_id}-logs.zip\""),
            ),
            (header::CACHE_CONTROL, "private, no-store"),
        ],
        Body::from_stream(stream),
    )
        .into_response())
}

pub async fn workflow_job_log_view(
    State(state): State<AppState>,
    Path(job_id): Path<i64>,
    user: AuthUser,
) -> ApiResult<Json<Value>> {
    let row = sqlx::query(
        r#"SELECT job.id,job.run_id,job.name,job.status,job.conclusion,job.started_at,
          job.completed_at,run.run_number,run.workflow_name,repo.owner,repo.name AS repository_name,
          repo.full_name,repo.installation_id
          FROM workflow_jobs job
          JOIN workflow_runs run ON run.id=job.run_id
          JOIN repositories repo ON repo.id=run.repository_id
          JOIN user_installations access ON access.installation_id=repo.installation_id
          WHERE job.id=? AND access.user_id=?"#,
    )
    .bind(job_id)
    .bind(&user.id)
    .fetch_optional(&state.database)
    .await?
    .ok_or_else(|| {
        ApiError::NotFound("Workflow job does not exist or is not accessible.".into())
    })?;
    let owner = row.get::<String, _>("owner");
    let repository = row.get::<String, _>("repository_name");
    let installation_id = row.get::<i64, _>("installation_id");
    let token = control_token(&state, &user.id, installation_id).await?;
    let job_endpoint = format!("/repos/{owner}/{repository}/actions/jobs/{job_id}");
    let (remote_job_result, remote_log_result) = tokio::join!(
        tokio::time::timeout(
            Duration::from_secs(8),
            state.github.get::<GitHubWorkflowJob>(&job_endpoint, &token),
        ),
        tokio::time::timeout(
            Duration::from_secs(8),
            github_job_log_text(&state, &owner, &repository, job_id, &token),
        ),
    );
    let remote_job = match remote_job_result {
        Ok(result) => result,
        Err(_) => Err(anyhow::anyhow!("GitHub job metadata request timed out")),
    };
    let metadata_warning = remote_job.as_ref().err().map(
        |_| "GitHub job metadata is temporarily unavailable; GridOps is using retained job state.",
    );
    let remote_log = remote_log_result.ok().and_then(Result::ok).flatten();
    let (raw_logs, source, truncated) = if let Some((logs, truncated)) = remote_log {
        (logs, "github", truncated)
    } else if let Some((logs, truncated)) = local_job_log_text(&state, &user, job_id).await? {
        (logs, "runner", truncated)
    } else {
        (String::new(), "pending", false)
    };
    let fallback_step;
    let (steps, status, conclusion, started_at, completed_at) = if let Ok(job) = &remote_job {
        (
            job.steps.as_slice(),
            job.status.as_str(),
            job.conclusion.as_deref(),
            job.started_at.as_deref(),
            job.completed_at.as_deref(),
        )
    } else {
        fallback_step = vec![GitHubWorkflowStep {
            name: row.get::<String, _>("name"),
            status: row.get::<String, _>("status"),
            conclusion: row.try_get::<Option<String>, _>("conclusion")?,
            number: 1,
            started_at: row.try_get::<Option<i64>, _>("started_at")?.map(iso),
            completed_at: row.try_get::<Option<i64>, _>("completed_at")?.map(iso),
        }];
        (
            fallback_step.as_slice(),
            row.get::<&str, _>("status"),
            row.try_get::<Option<&str>, _>("conclusion")?,
            None,
            None,
        )
    };
    let parsed = structure_job_log(&raw_logs, steps, source == "runner");
    let agent_state = crate::agent::job_agent_state(&state, &user, job_id, conclusion).await?;
    let started_at = started_at.map(ToOwned::to_owned).or_else(|| {
        row.try_get::<Option<i64>, _>("started_at")
            .ok()
            .flatten()
            .map(iso)
    });
    let completed_at = completed_at.map(ToOwned::to_owned).or_else(|| {
        row.try_get::<Option<i64>, _>("completed_at")
            .ok()
            .flatten()
            .map(iso)
    });
    Ok(Json(json!({
        "id": job_id,
        "runId": row.get::<i64, _>("run_id"),
        "runNumber": row.get::<i64, _>("run_number"),
        "workflowName": row.get::<String, _>("workflow_name"),
        "repository": row.get::<String, _>("full_name"),
        "name": row.get::<String, _>("name"),
        "status": status,
        "conclusion": conclusion,
        "startedAt": started_at,
        "completedAt": completed_at,
        "source": source,
        "truncated": truncated,
        "metadataWarning": metadata_warning,
        "hiddenDiagnosticLines": parsed.hidden_diagnostic_lines,
        "lineCount": parsed.line_count,
        "annotations": parsed.annotations.iter().map(log_annotation_json).collect::<Vec<_>>(),
        "steps": parsed.steps.iter().map(structured_step_json).collect::<Vec<_>>(),
        "agent": agent_state,
    })))
}

async fn github_job_log_text(
    state: &AppState,
    owner: &str,
    repository: &str,
    job_id: i64,
    token: &str,
) -> anyhow::Result<Option<(String, bool)>> {
    let response = state
        .http
        .get(format!(
            "https://api.github.com/repos/{owner}/{repository}/actions/jobs/{job_id}/logs"
        ))
        .bearer_auth(token)
        .header(header::ACCEPT, "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2026-03-10")
        .send()
        .await?;
    if matches!(response.status().as_u16(), 404 | 409 | 410) {
        return Ok(None);
    }
    let response = response.error_for_status()?;
    let bytes = response.bytes().await?;
    let truncated = bytes.len() > MAX_STRUCTURED_LOG_BYTES;
    let start = bytes.len().saturating_sub(MAX_STRUCTURED_LOG_BYTES);
    Ok(Some((
        String::from_utf8_lossy(&bytes[start..]).into_owned(),
        truncated,
    )))
}

async fn local_job_log_text(
    state: &AppState,
    user: &AuthUser,
    job_id: i64,
) -> ApiResult<Option<(String, bool)>> {
    let container_id = sqlx::query_scalar::<_, String>(
        r#"SELECT runner.container_id FROM runners runner
          JOIN runner_pools pool ON pool.id=runner.pool_id
          WHERE runner.deleted_at IS NULL AND runner.container_id IS NOT NULL
            AND (runner.current_job_id=? OR runner.last_job_id=?)
            AND EXISTS (SELECT 1 FROM runner_pool_installations mapped WHERE mapped.pool_id=pool.id)
            AND NOT EXISTS (
              SELECT 1 FROM runner_pool_installations mapped WHERE mapped.pool_id=pool.id
                AND NOT EXISTS (SELECT 1 FROM user_installations access
                  WHERE access.user_id=? AND access.installation_id=mapped.installation_id)
            )
          ORDER BY CASE WHEN runner.current_job_id=? THEN 0 ELSE 1 END,runner.updated_at DESC
          LIMIT 1"#,
    )
    .bind(job_id)
    .bind(job_id)
    .bind(&user.id)
    .bind(job_id)
    .fetch_optional(&state.database)
    .await?;
    if let Some(container_id) = container_id {
        let logs = manager_text(
            state,
            &format!("v1/runners/{container_id}/logs?tail=100000"),
        )
        .await?;
        return Ok(Some(truncate_log_text(logs)));
    }
    if let Some(logs) = fleet_job_output(state, user, job_id).await? {
        return Ok(Some(logs));
    }
    let row = sqlx::query(
        r#"SELECT stream.path FROM log_streams stream
          JOIN user_installations access ON access.installation_id=stream.installation_id
          WHERE stream.job_id=? AND stream.complete=1 AND access.user_id=?
          ORDER BY stream.created_at DESC LIMIT 1"#,
    )
    .bind(job_id)
    .bind(&user.id)
    .fetch_optional(&state.database)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let path = safe_log_path(state, row.get::<&str, _>("path"))?;
    let bytes = tokio::fs::read(path)
        .await
        .map_err(|error| ApiError::Internal(error.into()))?;
    let truncated = bytes.len() > MAX_STRUCTURED_LOG_BYTES;
    let start = bytes.len().saturating_sub(MAX_STRUCTURED_LOG_BYTES);
    Ok(Some((
        String::from_utf8_lossy(&bytes[start..]).into_owned(),
        truncated,
    )))
}

/// Output a fleet machine shipped for the runner that has, or last had, the
/// job. It grows while the job runs.
async fn fleet_job_output(
    state: &AppState,
    user: &AuthUser,
    job_id: i64,
) -> ApiResult<Option<(String, bool)>> {
    let row = sqlx::query(
        r#"SELECT stream.path,output.received_bytes>stream.size_bytes AS trimmed
          FROM fleet_output_streams output
          JOIN log_streams stream ON stream.id=output.log_stream_id
          JOIN runners runner ON runner.id=stream.runner_id
          JOIN runner_pools pool ON pool.id=runner.pool_id
          WHERE (runner.current_job_id=? OR runner.last_job_id=?)
            AND EXISTS (SELECT 1 FROM runner_pool_installations mapped WHERE mapped.pool_id=pool.id)
            AND NOT EXISTS (
              SELECT 1 FROM runner_pool_installations mapped WHERE mapped.pool_id=pool.id
                AND NOT EXISTS (SELECT 1 FROM user_installations access
                  WHERE access.user_id=? AND access.installation_id=mapped.installation_id)
            )
          ORDER BY CASE WHEN runner.current_job_id=? THEN 0 ELSE 1 END,stream.updated_at DESC
          LIMIT 1"#,
    )
    .bind(job_id)
    .bind(job_id)
    .bind(&user.id)
    .bind(job_id)
    .fetch_optional(&state.database)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let path = safe_log_path(state, row.get::<&str, _>("path"))?;
    let bytes = match tokio::fs::read(path).await {
        Ok(bytes) => bytes,
        // Nothing arrived yet, or the stream just moved to a trimmed file.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(ApiError::Internal(error.into())),
    };
    let truncated = row.get::<bool, _>("trimmed") || bytes.len() > MAX_STRUCTURED_LOG_BYTES;
    let start = bytes.len().saturating_sub(MAX_STRUCTURED_LOG_BYTES);
    Ok(Some((
        String::from_utf8_lossy(&bytes[start..]).into_owned(),
        truncated,
    )))
}

fn truncate_log_text(logs: String) -> (String, bool) {
    if logs.len() <= MAX_STRUCTURED_LOG_BYTES {
        return (logs, false);
    }
    let mut start = logs.len() - MAX_STRUCTURED_LOG_BYTES;
    while !logs.is_char_boundary(start) {
        start += 1;
    }
    (logs[start..].to_owned(), true)
}

pub async fn settings(
    State(state): State<AppState>,
    OptionalAuth(user): OptionalAuth,
) -> ApiResult<Json<Value>> {
    let Some(user) = user else {
        return Ok(Json(json!({ "authenticated": false, "data": null })));
    };
    let rows = sqlx::query("SELECT key,value FROM settings")
        .fetch_all(&state.database)
        .await?;
    let stored = rows
        .iter()
        .map(|row| {
            (
                row.get::<String, _>("key"),
                serde_json::from_str::<Value>(row.get::<&str, _>("value")).unwrap_or(Value::Null),
            )
        })
        .collect::<HashMap<_, _>>();
    let manager = match manager_json(&state, Method::GET, "v1/health", None).await {
        Ok(value) => {
            json!({
                "ok": true,
                "dockerVersion": value.get("dockerVersion"),
                "apiVersion": value.get("apiVersion"),
                "hostName": value.get("hostName"),
                "availableCpus": value.get("availableCpus"),
                "totalMemoryMb": value.get("totalMemoryMb"),
                "provisioningPaused": value.get("provisioningPaused"),
                "builtinHost": value.get("builtinHost"),
                "capacity": value.get("capacity"),
                "disk": value.get("disk"),
                // The Tart host's slots as the manager counts them, with the
                // agent's own runner cap and a warning when it is lower than
                // the slot limit; null without a Tart agent.
                "tartVmSlots": value.pointer("/providers/tart/vmSlots"),
            })
        }
        Err(error) => json!({ "ok": false, "error": error.to_string() }),
    };
    let users = if user.role == "admin" {
        let admin_count =
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM users WHERE role='admin'")
                .fetch_one(&state.database)
                .await?;
        sqlx::query("SELECT id,login,name,avatar_url,role,last_login_at FROM users ORDER BY login")
            .fetch_all(&state.database)
            .await?
            .iter()
            .map(|row| {
                let role = row.get::<String, _>("role");
                json!({
                    "id": row.get::<String, _>("id"),
                    "login": row.get::<String, _>("login"),
                    "name": row.try_get::<Option<String>, _>("name").ok().flatten(),
                    "avatarUrl": row.try_get::<Option<String>, _>("avatar_url").ok().flatten(),
                    "role": role,
                    "lastLoginAt": iso(row.get::<i64, _>("last_login_at")),
                    "canDemote": role != "admin" || admin_count > 1,
                })
            })
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    let configuration = configuration(&state).await?;
    let github_app = if configuration.github_app_control {
        let slug = state.github_app_slug().await.map_err(ApiError::Internal)?;
        Some(json!({
            "slug": &slug,
            "appUrl": format!("https://github.com/apps/{slug}"),
            "installUrl": format!("https://github.com/apps/{slug}/installations/new"),
        }))
    } else {
        None
    };
    let installation_rows = sqlx::query(
        r#"SELECT installation.id,installation.account_login,installation.account_type,
          installation.account_avatar_url,installation.repository_selection,
          installation.suspended_at,installation.last_synced_at,access.permission,
          (SELECT COUNT(*) FROM runner_pool_installations mapped
            WHERE mapped.installation_id=installation.id) AS pool_count
          FROM user_installations access
          JOIN installations installation ON installation.id=access.installation_id
          WHERE access.user_id=? ORDER BY installation.account_login"#,
    )
    .bind(&user.id)
    .fetch_all(&state.database)
    .await?;
    let installations = installation_rows
        .iter()
        .map(|row| {
            let id = row.get::<i64, _>("id");
            let account_login = row.get::<String, _>("account_login");
            let account_type = row.get::<String, _>("account_type");
            json!({
                "id": id,
                "accountLogin": &account_login,
                "accountType": &account_type,
                "accountAvatarUrl": row.try_get::<Option<String>, _>("account_avatar_url").ok().flatten(),
                "repositorySelection": row.get::<String, _>("repository_selection"),
                "permission": row.get::<String, _>("permission"),
                "suspended": row.try_get::<Option<i64>, _>("suspended_at").ok().flatten().is_some(),
                "lastSyncedAt": iso_optional(row.try_get::<Option<i64>, _>("last_synced_at").ok().flatten()),
                "poolCount": row.get::<i64, _>("pool_count"),
                "manageUrl": github_installation_settings_url(&account_type, &account_login, id),
            })
        })
        .collect::<Vec<_>>();
    Ok(Json(json!({ "authenticated": true, "data": {
        "configuration": configuration, "githubApp": github_app, "installations": installations,
        "manager": manager,
        "settings": {
            "logRetentionDays": stored_i64(&stored, "logRetentionDays", 30),
            "logStorageBudgetMb": stored_i64(&stored, "logStorageBudgetMb", 4096),
            "webhookRetentionDays": stored_i64(
                &stored,
                retention::WEBHOOK_RETENTION_DAYS_KEY,
                retention::DEFAULT_WEBHOOK_RETENTION_DAYS,
            ),
            "auditRetentionDays": stored_i64(&stored, "auditRetentionDays", 365),
            "reconcileIntervalSeconds": stored_i64(&stored, "reconcileIntervalSeconds", 30),
            "githubSyncIntervalSeconds": stored_i64(&stored, "githubSyncIntervalSeconds", 60),
            "autoUpdateImages": stored.get("autoUpdateImages").and_then(Value::as_bool).unwrap_or(false),
            "provisioningPaused": stored.get("provisioningPaused").and_then(Value::as_bool).unwrap_or(false),
            "builtinRunnerHostEnabled": builtin_host_enabled(&state).await,
            "builtinRunnerHostBudget": gridops_core::builtin_host::budget(&state.database).await,
            "macosVmSlots": gridops_core::tart_host::vm_slots(&state.database).await,
            "inventorySnapshotRetentionDays": stored_i64(
                &stored,
                snapshot_retention::RETENTION_DAYS_KEY,
                snapshot_retention::DEFAULT_RETENTION_DAYS,
            ),
        }, "user": { "id": user.id, "login": user.login, "role": user.role }, "users": users
    }})))
}

pub async fn save_settings(
    State(state): State<AppState>,
    _same_origin: SameOrigin,
    user: AuthUser,
    Json(input): Json<SystemSettings>,
) -> ApiResult<Json<Value>> {
    require_system_admin(&user)?;
    if !(1..=3_650).contains(&input.log_retention_days)
        || !(100..=1_048_576).contains(&input.log_storage_budget_mb)
        || !(1..=3_650).contains(&input.webhook_retention_days)
        || !(1..=3_650).contains(&input.audit_retention_days)
        || !(5..=3_600).contains(&input.reconcile_interval_seconds)
        || !(30..=3_600).contains(&input.github_sync_interval_seconds)
        || input
            .inventory_snapshot_retention_days
            .is_some_and(|days| !snapshot_retention::RETENTION_DAYS.contains(&days))
    {
        return Err(ApiError::BadRequest(
            "Retention or reconciliation settings are outside the supported range.".into(),
        ));
    }
    if input
        .macos_vm_slots
        .is_some_and(|slots| !gridops_core::tart_host::valid_vm_slots(slots))
    {
        return Err(ApiError::BadRequest(format!(
            "The Tart host's macOS VM slots must be 1 to {}; macOS runs at most {} macOS VMs at once.",
            gridops_core::tart_host::MAX_VM_SLOTS,
            gridops_core::tart_host::MAX_VM_SLOTS
        )));
    }
    let mut values = vec![
        ("logRetentionDays", json!(input.log_retention_days)),
        ("logStorageBudgetMb", json!(input.log_storage_budget_mb)),
        (
            retention::WEBHOOK_RETENTION_DAYS_KEY,
            json!(input.webhook_retention_days),
        ),
        ("auditRetentionDays", json!(input.audit_retention_days)),
        (
            "reconcileIntervalSeconds",
            json!(input.reconcile_interval_seconds),
        ),
        (
            "githubSyncIntervalSeconds",
            json!(input.github_sync_interval_seconds),
        ),
        ("autoUpdateImages", json!(input.auto_update_images)),
        ("provisioningPaused", json!(input.provisioning_paused)),
    ];
    if let Some(slots) = input.macos_vm_slots {
        values.push((gridops_core::tart_host::VM_SLOTS_KEY, json!(slots)));
    }
    if let Some(days) = input.inventory_snapshot_retention_days {
        values.push((snapshot_retention::RETENTION_DAYS_KEY, json!(days)));
    }
    let now = now_millis();
    let mut transaction = state.database.begin().await?;
    for (key, value) in values {
        sqlx::query("INSERT INTO settings (key,value,updated_by,updated_at) VALUES (?,?,?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value,updated_by=excluded.updated_by,updated_at=excluded.updated_at")
            .bind(key).bind(value.to_string()).bind(&user.id).bind(now).execute(&mut *transaction).await?;
    }
    transaction.commit().await?;
    if let Err(error) = manager_json(
        &state,
        Method::PUT,
        "v1/policy",
        Some(json!({
            "provisioningPaused": input.provisioning_paused,
            "tartVmSlots": gridops_core::tart_host::vm_slots(&state.database).await,
        })),
    )
    .await
    {
        tracing::warn!(error = ?error, "saved provisioning policy but manager synchronization is pending");
    }
    audit(&state, &user, "settings.updated", "system", Some("gridops"), json!({
        "logRetentionDays": input.log_retention_days, "logStorageBudgetMb": input.log_storage_budget_mb,
        "webhookRetentionDays": input.webhook_retention_days,
        "auditRetentionDays": input.audit_retention_days, "reconcileIntervalSeconds": input.reconcile_interval_seconds,
        "githubSyncIntervalSeconds": input.github_sync_interval_seconds,
        "autoUpdateImages": input.auto_update_images,
        "provisioningPaused": input.provisioning_paused,
        "macosVmSlots": input.macos_vm_slots,
        "inventorySnapshotRetentionDays": input.inventory_snapshot_retention_days,
    })).await?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BuiltinRunnerHostInput {
    builtin_host_enabled: bool,
}

/// Turns the built-in runner host on or off. An administrator only. The
/// change is stored, pushed to the runner manager so it enforces it too,
/// applied to the pools that depend on the host, and audited with the figure
/// before and after.
pub async fn save_builtin_runner_host(
    State(state): State<AppState>,
    _same_origin: SameOrigin,
    user: AuthUser,
    Json(input): Json<BuiltinRunnerHostInput>,
) -> ApiResult<Json<Value>> {
    require_system_admin(&user)?;
    let change = gridops_core::builtin_host::set_enabled(
        &state.database,
        &user.id,
        input.builtin_host_enabled,
    )
    .await
    .map_err(ApiError::Internal)?;
    gridops_core::builtin_host::sync_pool_states(&state.database)
        .await
        .map_err(ApiError::Internal)?;
    let policy = json!({
        "provisioningPaused": setting_bool(&state, "provisioningPaused", false).await,
        "builtinHostEnabled": change.after,
    });
    // The reconciler pushes the same policy every pass, so a manager that is
    // down now catches up; it refuses to start runners until it has.
    let manager_synced = manager_json(&state, Method::PUT, "v1/policy", Some(policy))
        .await
        .map_err(|error| {
            tracing::warn!(error = ?error, "saved the built-in runner host setting but manager synchronization is pending");
        })
        .is_ok();
    let affected_pools = if change.after {
        Vec::new()
    } else {
        sqlx::query("SELECT id,name FROM runner_pools WHERE state=? ORDER BY name")
            .bind(gridops_core::builtin_host::POOL_STATE)
            .fetch_all(&state.database)
            .await?
            .iter()
            .map(|row| json!({ "id": row.get::<String, _>("id"), "name": row.get::<String, _>("name") }))
            .collect()
    };
    let runners_on_host = gridops_core::builtin_host::live_runner_count(&state.database)
        .await
        .map_err(ApiError::Internal)?;
    if change.changed() {
        audit(
            &state,
            &user,
            "settings.builtin_runner_host_changed",
            "system",
            Some("gridops"),
            json!({
                "setting": gridops_core::builtin_host::SETTING_KEY,
                "before": change.before,
                "after": change.after,
                "poolsWithoutFleetExecution": affected_pools.len(),
                "runnersOnBuiltinHost": runners_on_host,
            }),
        )
        .await?;
    }
    Ok(Json(json!({
        "ok": true,
        "builtinRunnerHostEnabled": change.after,
        "changed": change.changed(),
        "managerSynced": manager_synced,
        "cannotRunPools": affected_pools,
        "runnersOnBuiltinHost": runners_on_host,
    })))
}

/// The figures of the built-in host's budget that can be set, as the request
/// names them.
const BUILTIN_BUDGET_FIELDS: [&str; 2] = ["cpuMillis", "memoryMib"];

/// What a budget request does to one figure.
#[derive(Clone, Copy)]
enum BudgetEdit {
    /// Left out: kept as it is.
    Keep,
    /// `null`: back to the runner manager's own figure.
    Clear,
    Set(i64),
}

impl BudgetEdit {
    fn apply(self, current: Option<i64>) -> Option<i64> {
        match self {
            Self::Keep => current,
            Self::Clear => None,
            Self::Set(figure) => Some(figure),
        }
    }

    const fn set(self) -> Option<i64> {
        match self {
            Self::Set(figure) => Some(figure),
            Self::Keep | Self::Clear => None,
        }
    }
}

fn budget_figure(fields: &serde_json::Map<String, Value>, key: &str) -> ApiResult<BudgetEdit> {
    match fields.get(key) {
        None => Ok(BudgetEdit::Keep),
        Some(Value::Null) => Ok(BudgetEdit::Clear),
        Some(value) => match value.as_i64() {
            Some(figure) if figure > 0 => Ok(BudgetEdit::Set(figure)),
            Some(_) => Err(ApiError::BadRequest(format!(
                "{key} must be above zero, or null to use the runner manager's own figure."
            ))),
            None => Err(ApiError::BadRequest(format!(
                "{key} must be a whole number or null."
            ))),
        },
    }
}

/// Changes the built-in runner host's budget: how much of the machine `GridOps`
/// runs on it may fill with runners, in the units of a fleet machine's
/// budget. An administrator only. A figure left out is kept; `null` returns it
/// to the runner manager's own (`GRIDOPS_RUNNER_CPU_BUDGET` /
/// `GRIDOPS_RUNNER_MEMORY_BUDGET_MB`, or 95% of the host). A figure must be
/// above zero and no more than the host reports, so one can only be set while
/// the manager reports its host. The change is stored, pushed to the manager,
/// and audited with the figures before and after.
pub async fn save_builtin_runner_host_budget(
    State(state): State<AppState>,
    _same_origin: SameOrigin,
    user: AuthUser,
    Json(input): Json<Value>,
) -> ApiResult<Json<Value>> {
    require_system_admin(&user)?;
    let Value::Object(fields) = input else {
        return Err(ApiError::BadRequest(
            "Send a JSON object with cpuMillis, memoryMib or both.".into(),
        ));
    };
    if fields.is_empty() {
        return Err(ApiError::BadRequest(
            "Send cpuMillis, memoryMib or both; nothing was changed.".into(),
        ));
    }
    if let Some(unknown) = fields
        .keys()
        .find(|key| !BUILTIN_BUDGET_FIELDS.contains(&key.as_str()))
    {
        return Err(ApiError::BadRequest(format!(
            "Unknown field {unknown}; the built-in host's budget has cpuMillis and memoryMib."
        )));
    }
    let cpu = budget_figure(&fields, "cpuMillis")?;
    let memory = budget_figure(&fields, "memoryMib")?;
    if cpu.set().is_some() || memory.set().is_some() {
        let health = manager_json(&state, Method::GET, "v1/health", None)
            .await
            .ok();
        let reported_cpus = health
            .as_ref()
            .and_then(|value| value.get("availableCpus"))
            .and_then(Value::as_f64)
            .filter(|cpus| *cpus > 0.0);
        let reported_memory = health
            .as_ref()
            .and_then(|value| value.get("totalMemoryMb"))
            .and_then(Value::as_i64)
            .filter(|memory| *memory > 0);
        let (Some(cpus), Some(memory_mb)) = (reported_cpus, reported_memory) else {
            return Err(ApiError::ServiceUnavailable(
                "The runner manager has not reported its host's CPUs and memory, so the built-in host's budget can't be checked or set now. A figure can still be cleared (null).".into(),
            ));
        };
        if let Some(millis) = cpu.set()
            && millis as f64 > (cpus * 1_000.0).round()
        {
            return Err(ApiError::BadRequest(format!(
                "CPU can't exceed the {cpus} cores the built-in host reports."
            )));
        }
        if let Some(mib) = memory.set()
            && mib > memory_mb
        {
            return Err(ApiError::BadRequest(format!(
                "Memory can't exceed the {memory_mb} MB the built-in host reports."
            )));
        }
    }
    let current = gridops_core::builtin_host::budget(&state.database).await;
    let next = gridops_core::builtin_host::Budget {
        cpu_millis: cpu.apply(current.cpu_millis),
        memory_mib: memory.apply(current.memory_mib),
    };
    let change = gridops_core::builtin_host::set_budget(&state.database, &user.id, next)
        .await
        .map_err(ApiError::Internal)?;
    let policy = gridops_core::builtin_host::manager_policy(
        &state.database,
        setting_bool(&state, "provisioningPaused", false).await,
    )
    .await;
    // The reconciler pushes the same policy every pass, so a manager that is
    // down now catches up.
    let synced = manager_json(&state, Method::PUT, "v1/policy", Some(policy))
        .await
        .map_err(|error| {
            tracing::warn!(error = ?error, "saved the built-in runner host budget but manager synchronization is pending");
        })
        .ok();
    if change.changed() {
        audit(
            &state,
            &user,
            "settings.builtin_runner_host_budget_changed",
            "system",
            Some("gridops"),
            json!({
                "setting": gridops_core::builtin_host::BUDGET_KEY,
                "before": change.before,
                "after": change.after,
            }),
        )
        .await?;
    }
    Ok(Json(json!({
        "ok": true,
        "budget": change.after,
        "changed": change.changed(),
        "managerSynced": synced.is_some(),
        "effective": synced
            .as_ref()
            .and_then(|value| value.get("builtinHostBudget"))
            .cloned()
            .unwrap_or(Value::Null),
    })))
}

pub async fn bitbucket_connections(
    State(state): State<AppState>,
    user: AuthUser,
) -> ApiResult<Json<Value>> {
    let rows = sqlx::query(
        r#"SELECT id,name,workspace,workspace_uuid,created_at,updated_at
           FROM bitbucket_connections ORDER BY lower(name),id"#,
    )
    .fetch_all(&state.database)
    .await?;
    Ok(Json(json!({
        "canManage": user.role == "admin",
        "items": rows
            .iter()
            .map(|row| bitbucket_connection_json(row, user.role == "admin"))
            .collect::<Vec<_>>()
    })))
}

pub async fn create_bitbucket_connection(
    State(state): State<AppState>,
    _same_origin: SameOrigin,
    user: AuthUser,
    Json(input): Json<CreateBitbucketConnection>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    require_system_admin(&user)?;
    let name = bitbucket_connection_name(&input.name)?;
    let workspace = input.workspace.trim().to_lowercase();
    let access_token = bitbucket_access_token(&input.access_token)?;
    if workspace.is_empty()
        || workspace.len() > 255
        || !workspace.chars().all(|character| {
            character.is_ascii_lowercase()
                || character.is_ascii_digit()
                || character == '-'
                || character == '_'
        })
    {
        return Err(ApiError::BadRequest(
            "Bitbucket workspace must contain lowercase letters, numbers, hyphens, or underscores."
                .into(),
        ));
    }
    // Each workspace is connected once; checking first saves a round trip to
    // Bitbucket and names the connection to edit instead.
    if let Some(existing) =
        sqlx::query_scalar::<_, String>("SELECT name FROM bitbucket_connections WHERE workspace=?")
            .bind(&workspace)
            .fetch_optional(&state.database)
            .await?
    {
        return Err(duplicate_bitbucket_workspace(&workspace, &existing));
    }

    let verified_workspace = state
        .bitbucket
        .workspace(&workspace, access_token)
        .await
        .map_err(|error| ApiError::BadRequest(error.to_string()))?;
    if verified_workspace.slug.is_empty() || verified_workspace.uuid.is_empty() {
        return Err(ApiError::BadRequest(
            "Bitbucket returned an incomplete workspace identity.".into(),
        ));
    }
    state
        .bitbucket
        .verify_runner_access(&verified_workspace.slug, access_token)
        .await
        .map_err(|error| ApiError::BadRequest(error.to_string()))?;
    let id = uuid::Uuid::new_v4().to_string();
    let access_token_key = format!("bitbucket.connection.{id}.access_token");
    let now = now_millis();
    let sealed = state.vault.seal(access_token).map_err(ApiError::Internal)?;
    let mut transaction = state.database.begin().await?;
    let result = async {
        sqlx::query(
            r#"INSERT INTO runtime_secrets (key,value,updated_by,updated_at) VALUES (?,?,?,?)"#,
        )
        .bind(&access_token_key)
        .bind(sealed)
        .bind(&user.id)
        .bind(now)
        .execute(&mut *transaction)
        .await?;
        sqlx::query(
            r#"INSERT INTO bitbucket_connections
              (id,name,workspace,workspace_uuid,access_token_key,created_by,created_at,updated_at)
              VALUES (?,?,?,?,?,?,?,?)"#,
        )
        .bind(&id)
        .bind(name)
        .bind(&verified_workspace.slug)
        .bind(&verified_workspace.uuid)
        .bind(&access_token_key)
        .bind(&user.id)
        .bind(now)
        .bind(now)
        .execute(&mut *transaction)
        .await?;
        Ok::<(), ApiError>(())
    }
    .await;
    if let Err(error) = result {
        transaction.rollback().await?;
        if let ApiError::Internal(cause) = &error
            && cause
                .downcast_ref::<sqlx::Error>()
                .and_then(sqlx::Error::as_database_error)
                .is_some_and(|database| database.is_unique_violation())
        {
            return Err(duplicate_bitbucket_workspace(
                &verified_workspace.slug,
                "another connection",
            ));
        }
        return Err(error);
    }
    transaction.commit().await?;
    audit(
        &state,
        &user,
        "bitbucket.connection_created",
        "bitbucket_connection",
        Some(&id),
        json!({ "name": name, "workspace": verified_workspace.slug }),
    )
    .await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "id": id,
            "provider": "bitbucket",
            "name": name,
            "workspace": verified_workspace.slug,
            "workspaceUuid": verified_workspace.uuid,
        })),
    ))
}

fn bitbucket_connection_name(value: &str) -> ApiResult<&str> {
    let name = value.trim();
    if !(2..=80).contains(&name.len()) || name.contains(['\r', '\n']) {
        return Err(ApiError::BadRequest(
            "Bitbucket connection name must contain 2-80 visible characters.".into(),
        ));
    }
    Ok(name)
}

fn bitbucket_access_token(value: &str) -> ApiResult<&str> {
    let token = value.trim();
    if !(20..=4_096).contains(&token.len()) || token.contains(['\r', '\n']) {
        return Err(ApiError::BadRequest(
            "Bitbucket API token is invalid.".into(),
        ));
    }
    Ok(token)
}

fn duplicate_bitbucket_workspace(workspace: &str, existing: &str) -> ApiError {
    ApiError::Conflict(format!(
        "bitbucket.org/{workspace} is already connected as {existing}. Edit that connection to rename it or replace its token."
    ))
}

fn bitbucket_connection_json(row: &sqlx::sqlite::SqliteRow, can_manage: bool) -> Value {
    json!({
        "id": row.get::<String, _>("id"),
        "provider": "bitbucket",
        "name": row.get::<String, _>("name"),
        "workspace": row.get::<String, _>("workspace"),
        "workspaceUuid": row.get::<String, _>("workspace_uuid"),
        "createdAt": iso(row.get::<i64, _>("created_at")),
        "updatedAt": iso(row.get::<i64, _>("updated_at")),
        "canManage": can_manage,
    })
}

pub async fn update_bitbucket_connection(
    State(state): State<AppState>,
    _same_origin: SameOrigin,
    user: AuthUser,
    Path(connection_id): Path<String>,
    Json(input): Json<UpdateBitbucketConnection>,
) -> ApiResult<Json<Value>> {
    require_system_admin(&user)?;
    let name = bitbucket_connection_name(&input.name)?;
    let connection = sqlx::query(
        "SELECT workspace,workspace_uuid,access_token_key FROM bitbucket_connections WHERE id=?",
    )
    .bind(&connection_id)
    .fetch_optional(&state.database)
    .await?
    .ok_or_else(|| ApiError::NotFound("That Bitbucket connection does not exist.".into()))?;
    let workspace = connection.get::<String, _>("workspace");
    let replacement = input
        .access_token
        .as_deref()
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .map(bitbucket_access_token)
        .transpose()?;
    let sealed = match replacement {
        Some(token) => {
            let verified = state
                .bitbucket
                .workspace(&workspace, token)
                .await
                .map_err(|error| ApiError::BadRequest(error.to_string()))?;
            // Pools and runners are tied to this workspace; a token for any
            // other one would silently retarget them.
            if verified.uuid != connection.get::<String, _>("workspace_uuid") {
                return Err(ApiError::BadRequest(format!(
                    "That token can't access bitbucket.org/{workspace}."
                )));
            }
            state
                .bitbucket
                .verify_runner_access(&workspace, token)
                .await
                .map_err(|error| ApiError::BadRequest(error.to_string()))?;
            Some(state.vault.seal(token).map_err(ApiError::Internal)?)
        }
        None => None,
    };
    let now = now_millis();
    let mut transaction = state.database.begin().await?;
    if let Some(sealed) = &sealed {
        sqlx::query("UPDATE runtime_secrets SET value=?,updated_by=?,updated_at=? WHERE key=?")
            .bind(sealed)
            .bind(&user.id)
            .bind(now)
            .bind(connection.get::<&str, _>("access_token_key"))
            .execute(&mut *transaction)
            .await?;
    }
    sqlx::query("UPDATE bitbucket_connections SET name=?,updated_at=? WHERE id=?")
        .bind(name)
        .bind(now)
        .bind(&connection_id)
        .execute(&mut *transaction)
        .await?;
    transaction.commit().await?;
    audit(
        &state,
        &user,
        "bitbucket.connection_updated",
        "bitbucket_connection",
        Some(&connection_id),
        json!({ "name": name, "workspace": workspace, "tokenReplaced": sealed.is_some() }),
    )
    .await?;
    let row = sqlx::query(
        "SELECT id,name,workspace,workspace_uuid,created_at,updated_at FROM bitbucket_connections WHERE id=?",
    )
    .bind(&connection_id)
    .fetch_one(&state.database)
    .await?;
    Ok(Json(bitbucket_connection_json(&row, true)))
}

pub async fn delete_bitbucket_connection(
    State(state): State<AppState>,
    _same_origin: SameOrigin,
    user: AuthUser,
    Path(connection_id): Path<String>,
) -> ApiResult<StatusCode> {
    require_system_admin(&user)?;
    let connection =
        sqlx::query("SELECT name,workspace,access_token_key FROM bitbucket_connections WHERE id=?")
            .bind(&connection_id)
            .fetch_optional(&state.database)
            .await?
            .ok_or_else(|| {
                ApiError::NotFound("That Bitbucket connection does not exist.".into())
            })?;
    let name = connection.get::<String, _>("name");
    // Deleting would drop the pool assignments and strand registered runners,
    // which need this connection's token to be removed from Bitbucket.
    let pools = sqlx::query_scalar::<_, String>(
        r#"SELECT pool.name FROM runner_pool_bitbucket_connections membership
          JOIN runner_pools pool ON pool.id=membership.pool_id
          WHERE membership.connection_id=? ORDER BY lower(pool.name)"#,
    )
    .bind(&connection_id)
    .fetch_all(&state.database)
    .await?;
    if !pools.is_empty() {
        return Err(ApiError::Conflict(format!(
            "{name} is used by {} {}. Remove it from {} first.",
            if pools.len() == 1 { "pool" } else { "pools" },
            pools.join(", "),
            if pools.len() == 1 {
                "that pool"
            } else {
                "those pools"
            },
        )));
    }
    let runners = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM runners WHERE bitbucket_connection_id=? AND deleted_at IS NULL",
    )
    .bind(&connection_id)
    .fetch_one(&state.database)
    .await?;
    if runners > 0 {
        return Err(ApiError::Conflict(format!(
            "{runners} runner{} registered through {name} still exist. Remove {} first.",
            if runners == 1 { "" } else { "s" },
            if runners == 1 { "it" } else { "them" },
        )));
    }
    let mut transaction = state.database.begin().await?;
    sqlx::query("DELETE FROM bitbucket_connections WHERE id=?")
        .bind(&connection_id)
        .execute(&mut *transaction)
        .await?;
    sqlx::query("DELETE FROM runtime_secrets WHERE key=?")
        .bind(connection.get::<&str, _>("access_token_key"))
        .execute(&mut *transaction)
        .await?;
    transaction.commit().await?;
    audit(
        &state,
        &user,
        "bitbucket.connection_deleted",
        "bitbucket_connection",
        Some(&connection_id),
        json!({ "name": name, "workspace": connection.get::<String, _>("workspace") }),
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn database_backup(State(state): State<AppState>, user: AuthUser) -> ApiResult<Response> {
    require_system_admin(&user)?;
    let backup_name = format!(
        "gridops-backup-{}.sqlite",
        Utc::now().format("%Y%m%d-%H%M%S")
    );
    let backup_path = state.config.database_path().with_file_name(format!(
        "{}.{}",
        backup_name,
        uuid::Uuid::new_v4()
    ));
    sqlx::query("VACUUM INTO ?")
        .bind(backup_path.to_string_lossy().as_ref())
        .execute(&state.database)
        .await?;
    let bytes = tokio::fs::read(&backup_path)
        .await
        .map_err(|error| ApiError::Internal(error.into()))?;
    tokio::fs::remove_file(&backup_path)
        .await
        .map_err(|error| ApiError::Internal(error.into()))?;
    Ok((
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "application/vnd.sqlite3"),
            (
                header::CONTENT_DISPOSITION,
                &format!("attachment; filename=\"{backup_name}\""),
            ),
            (header::CACHE_CONTROL, "private, no-store"),
        ],
        Body::from(bytes),
    )
        .into_response())
}

/// Whether the API leaves the starts of a pool to the reconciler. A Tart
/// start can wait in the line for a VM slot on the Mac for longer than the
/// API's 30 second request limit, so the API records the desired size and
/// answers; the reconciler's next pass starts the runners, through the same
/// line as every other start. A pool with only Docker keeps starting in the
/// request. (Open question 1 of #96.)
///
/// A pool with GitLab targets never starts in the request either: GitLab
/// runner registration belongs to the reconciler's GitLab module (#139, D14),
/// so the API's in-request start only ever serves GitHub or Bitbucket.
fn starts_belong_to_reconciler(providers: &[String], has_gitlab_targets: bool) -> bool {
    has_gitlab_targets || providers.iter().any(|provider| provider == "tart")
}

/// The API's own runner start, in a task that outlives the request that asked
/// for it. A request ends after 30 seconds, or when its client goes away; the
/// start would stop where it was, and what it had made for a runner deleted
/// meanwhile would stay (#412).
async fn provision(
    state: &AppState,
    user: &AuthUser,
    pool_id: &str,
    preferred_repository_id: Option<i64>,
) -> ApiResult<Value> {
    let (state, user, pool_id) = (state.clone(), user.clone(), pool_id.to_owned());
    tokio::spawn(async move {
        provision_to_its_end(&state, &user, &pool_id, preferred_repository_id).await
    })
    .await
    .map_err(|error| ApiError::Internal(error.into()))?
}

async fn provision_to_its_end(
    state: &AppState,
    user: &AuthUser,
    pool_id: &str,
    preferred_repository_id: Option<i64>,
) -> ApiResult<Value> {
    let pool = pool_access(state, user, pool_id).await?;
    assert_pool_admin(state, user, pool_id).await?;
    if pool.paused {
        return Err(ApiError::Conflict("Runner pool is paused.".into()));
    }
    if setting_bool(state, "provisioningPaused", false).await {
        return Err(ApiError::Conflict(
            "Runner provisioning is globally paused.".into(),
        ));
    }
    let runner_id = uuid::Uuid::new_v4().to_string();
    let suffix = uuid::Uuid::new_v4().simple().to_string()[..8].to_owned();
    let runner_name = format!("{}-{suffix}", pool.name);
    let target_repository = if pool.scope == "repository" {
        let preferred = if let Some(repository_id) = preferred_repository_id {
            sqlx::query(
                r#"SELECT repo.id,repo.installation_id,repo.owner,repo.name FROM runner_pool_repositories membership
                   JOIN repositories repo ON repo.id=membership.repository_id
                   WHERE membership.pool_id=? AND membership.repository_id=? AND repo.archived=0"#,
            )
            .bind(pool_id)
            .bind(repository_id)
            .fetch_optional(&state.database)
            .await?
            .map(|row| RepositoryCapacity {
                repository_id: row.get("id"),
                installation_id: row.get("installation_id"),
                owner: row.get("owner"),
                name: row.get("name"),
                queued: 0,
                active: 0,
                busy: 0,
                prioritised: 0,
                prioritised_since: None,
            })
        } else {
            None
        };
        Some(
            match preferred {
                Some(repository) => Some(repository),
                None => {
                    next_runner_repository(&state.database, pool_id, pool.queue_scale_factor)
                        .await?
                }
            }
            .ok_or_else(|| {
                ApiError::Conflict("Runner pool has no available repositories.".into())
            })?,
        )
    } else {
        None
    };
    let mut providers = json_array(&pool.providers);
    // This path starts runners through the manager on the host GridOps runs
    // on, whatever the pool's fleet settings say. Docker is that host.
    if !builtin_host_enabled(state).await {
        providers.retain(|provider| provider != "docker");
        if providers.is_empty() {
            return Err(builtin_host_refusal());
        }
    }
    let labels = json_array(&pool.labels);
    let pending_bitbucket_connection = next_bitbucket_connection(state, pool_id).await?;
    let provider =
        if pending_bitbucket_connection.is_some() && providers.iter().any(|item| item == "tart") {
            "tart".to_owned()
        } else {
            next_runner_provider(
                &state.database,
                pool_id,
                target_repository
                    .as_ref()
                    .map(|repository| repository.repository_id),
                &providers,
                &labels,
                pool.queue_scale_factor,
            )
            .await?
            .ok_or_else(|| ApiError::Conflict("Runner pool has no configured providers.".into()))?
        };
    let bitbucket_connection = (provider == "tart")
        .then_some(pending_bitbucket_connection)
        .flatten();
    let plan = gridops_core::ProvisioningPlan::for_selected_provider(
        &provider,
        if bitbucket_connection.is_some() {
            gridops_core::fleet::CiPlatform::Bitbucket
        } else {
            gridops_core::fleet::CiPlatform::Github
        },
        &pool.mode,
        pool.ephemeral,
        &pool.macos_runtime,
        &pool.docker_image,
        &pool.tart_image,
    );
    let platform = plan.platform;
    let runner_mode = plan.mode.as_str();
    let runner_ephemeral = plan.ephemeral;
    let runtime = plan.runtime.as_str();
    let image = plan.image.as_str();
    let capacity_lease = reserve_runner_capacity(
        state,
        &runner_id,
        pool_id,
        &provider,
        runtime,
        pool.cpu_limit,
        pool.memory_limit_mb,
    )
    .await?;
    let now = now_millis();
    // The pool may have been marked `deleting` since it was read above, so the
    // insert asks again (#402), and whether it is below its maximum: a pass of
    // the reconciler may have started runners meanwhile (#409).
    // It names no run: this is always one of the pool's plain runners, and no
    // run counts it as on the way, though the pool's per-run setting is on and
    // runs wait (#409). The reconciler starts theirs.
    let recorded = sqlx::query(concat!(
        "INSERT INTO runners (id,pool_id,target_repository_id,name,provider,ci_platform,bitbucket_connection_id,status,ephemeral,configuration_version,runtime,created_at,updated_at) SELECT ?,?,?,?,?,?,?,'starting',?,?,?,?,? WHERE ",
        gridops_core::pool_takes_a_runner!("?", "0"),
    ))
        .bind(&runner_id).bind(pool_id)
        .bind((platform == "github").then(|| target_repository.as_ref().map(|repository| repository.repository_id)).flatten())
        .bind(&runner_name).bind(&provider).bind(platform).bind(bitbucket_connection.as_ref().map(|connection| &connection.id)).bind(runner_ephemeral)
        .bind(pool.configuration_version).bind(runtime).bind(now).bind(now).bind(pool_id).execute(&state.database).await
        .map(|inserted| inserted.rows_affected() > 0);
    if !matches!(recorded, Ok(true))
        && gridops_core::failure_cleanup(true, false, false).release_capacity
    {
        release_runner_capacity(state, &capacity_lease).await;
    }
    if !recorded? {
        let stays: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM runner_pools WHERE id=? AND state!='deleting')",
        )
        .bind(pool_id)
        .fetch_one(&state.database)
        .await?;
        return Err(if stays {
            ApiError::Conflict("The pool already has its maximum number of runners.".into())
        } else {
            pool_being_deleted()
        });
    }
    // What `undo_start` has to know when the runner is deleted meanwhile (#412).
    let mut github_registration: Option<i64> = None;
    let mut bitbucket_registration: Option<String> = None;
    let result = async {
        let mut request = json!({
            "runnerId": runner_id, "poolId": pool_id, "name": runner_name, "image": image,
            "mode": runner_mode, "provider": provider, "runtime": runtime, "platform": platform, "labels": &labels, "cpuLimit": pool.cpu_limit,
            "memoryLimitMb": pool.memory_limit_mb, "network": state.config.runner_network(),
            "capacityLease": &capacity_lease,
            "pullImage": setting_bool(state, "autoUpdateImages", false).await,
        });
        let (github_runner_id, bitbucket_runner_uuid) = if let Some(connection) = &bitbucket_connection {
            let access_token = state
                .runtime_secret(&connection.access_token_key)
                .await
                .map_err(ApiError::Internal)?
                .ok_or_else(|| ApiError::Conflict("Bitbucket workspace credentials are unavailable.".into()))?;
            let bitbucket_labels = bitbucket_runner_labels(&pool.name, &labels)?;
            let runner = state
                .bitbucket
                .create_runner(
                    &gridops_core::BitbucketRunnerTarget::Workspace { workspace: connection.workspace.clone() },
                    &access_token,
                    &runner_name,
                    &bitbucket_labels,
                )
                .await
                .map_err(ApiError::Internal)?;
            bitbucket_registration = Some(runner.uuid.clone());
            let oauth_secret = runner.oauth_client.secret.ok_or_else(|| {
                ApiError::Internal(anyhow::anyhow!("Bitbucket did not return the runner OAuth secret."))
            })?;
            request["bitbucket"] = json!({
                "accountUuid": connection.workspace_uuid,
                "runnerUuid": runner.uuid,
                "oauthClientId": runner.oauth_client.id,
            });
            request["bitbucketOauthClientSecret"] = Value::String(oauth_secret);
            (None, Some(runner.uuid))
        } else {
            let target_installation_id = target_repository
                .as_ref()
                .map_or(pool.installation_id, |repository| repository.installation_id);
            let token = control_token(state, &user.id, target_installation_id).await?;
            let target = match &target_repository {
                Some(repository) => RunnerTarget::Repository {
                    owner: &repository.owner,
                    repository: &repository.name,
                },
                None => RunnerTarget::Organization { organization: &pool.account_login },
            };
            if pool.ephemeral {
                let jit = state.github.generate_jit_config(target, &token, &JitRequest {
                    name: runner_name.clone(), runner_group_id: pool.runner_group_id,
                    labels: effective_runner_labels(&provider, &labels, pool.exclusive_labels), work_folder: "_work".into(),
                }).await.map_err(ApiError::Internal)?;
                request["jitConfig"] = Value::String(jit.encoded_jit_config);
                (Some(jit.runner.id), None)
            } else {
                let registration = state.github.generate_registration_token(target, &token)
                    .await.map_err(ApiError::Internal)?;
                request["registrationToken"] = Value::String(registration.token);
                request["registrationUrl"] = Value::String(runner_registration_url(
                    &pool.account_login,
                    target_repository.as_ref(),
                ));
                if pool.scope == "organization" && pool.runner_group_id != 1 {
                    let group = state.github.runner_group_name(
                        &pool.account_login, pool.runner_group_id, &token,
                    ).await.map_err(ApiError::Internal)?;
                    request["runnerGroup"] = Value::String(group);
                }
                (None, None)
            }
        };
        github_registration = github_runner_id;
        // Deleted while it was registered, or below while its container was made
        // (#412): the deletion could not find either on the row.
        if !still_wanted(&state.database, &runner_id, github_runner_id).await? {
            return Ok(None);
        }
        let manager = manager_json(state, Method::POST, "v1/runners", Some(request)).await?;
        let container_id = manager.get("id").and_then(Value::as_str).ok_or_else(|| ApiError::ServiceUnavailable("Runner manager returned an invalid container identifier.".into()))?;
        let status = if manager.get("state").and_then(Value::as_str) == Some("running") { "online" } else { "starting" };
        let updated = now_millis();
        let recorded = sqlx::query("UPDATE runners SET github_runner_id=?,bitbucket_runner_uuid=?,container_id=?,container_name=?,status=?,registered_at=?,last_heartbeat_at=?,updated_at=? WHERE id=? AND deleted_at IS NULL")
            .bind(github_runner_id).bind(&bitbucket_runner_uuid).bind(container_id).bind(manager.get("name").and_then(Value::as_str)).bind(status)
            .bind(updated).bind(updated).bind(updated).bind(&runner_id).execute(&state.database).await?;
        if recorded.rows_affected() == 0 {
            return Ok(None);
        }
        sqlx::query("INSERT INTO runner_events (id,runner_id,pool_id,event,message,metadata,created_at) VALUES (?,?,?,'Runner started',?,?,?)")
            .bind(uuid::Uuid::new_v4().to_string()).bind(&runner_id).bind(pool_id).bind(format!("{runner_name} started in pool {}", pool.name))
            .bind(json!({ "containerId": container_id, "platform": platform, "githubRunnerId": github_runner_id, "bitbucketRunnerUuid": bitbucket_runner_uuid, "mode": runner_mode, "provider": provider, "repositoryId": (platform == "github").then(|| target_repository.as_ref().map(|repository| repository.repository_id)).flatten() }).to_string()).bind(updated).execute(&state.database).await?;
        audit(state, user, "runner.provisioned", "runner", Some(&runner_id), json!({ "poolId": pool_id, "containerId": container_id, "platform": platform, "githubRunnerId": github_runner_id, "bitbucketRunnerUuid": bitbucket_runner_uuid, "mode": runner_mode, "provider": provider, "repositoryId": (platform == "github").then(|| target_repository.as_ref().map(|repository| repository.repository_id)).flatten() })).await?;
        Ok::<Option<Value>, ApiError>(Some(json!({ "runnerId": runner_id, "status": status })))
    }.await;
    let failure = match result {
        Ok(Some(started)) => return Ok(started),
        Ok(None) => None,
        Err(error) => Some(error),
    };
    if gridops_core::failure_cleanup(true, false, false).release_capacity {
        release_runner_capacity(state, &capacity_lease).await;
    }
    if let Some(error) = failure {
        // Wherever the start failed: its row never names the registration, so
        // the runner's deletion could not remove it.
        if let (Some(connection), Some(runner_uuid)) =
            (&bitbucket_connection, bitbucket_registration.as_deref())
            && let Err(cleanup_error) =
                remove_bitbucket_registration(state, connection, runner_uuid).await
        {
            tracing::error!(runner_id = %runner_id, runner_uuid, error = ?cleanup_error, "could not remove the Bitbucket runner of a failed start; nothing tries again");
        }
        let message = error.to_string().chars().take(2_000).collect::<String>();
        let recorded = sqlx::query("UPDATE runners SET status='failed',failure_reason=?,updated_at=? WHERE id=? AND deleted_at IS NULL")
            .bind(&message)
            .bind(now_millis())
            .bind(&runner_id)
            .execute(&state.database)
            .await;
        if !deleted_meanwhile(&state.database, &runner_id, recorded).await? {
            sqlx::query("INSERT INTO runner_events (id,runner_id,pool_id,level,event,message,created_at) VALUES (?,?,?,'error','Runner provisioning failed',?,?)")
                .bind(uuid::Uuid::new_v4().to_string()).bind(&runner_id).bind(pool_id).bind(message).bind(now_millis()).execute(&state.database).await?;
            return Err(error);
        }
        tracing::info!(runner_id = %runner_id, error = %message, "the start of a deleted runner failed");
    }
    undo_start(
        state,
        user,
        &DeletedStart {
            pool: &pool,
            runner_id: &runner_id,
            runner_name: &runner_name,
            provider: &provider,
            repository: target_repository.as_ref(),
            github_runner_id: github_registration,
            bitbucket: bitbucket_connection.as_ref(),
            bitbucket_runner_uuid: bitbucket_registration.as_deref(),
        },
    )
    .await;
    Err(ApiError::Conflict(
        "The runner was deleted while it started.".into(),
    ))
}

/// A pool in `deleting` may have lost part of its history already, so nothing
/// changes it or puts it back to work: only another delete request, which
/// finishes the deletion (#402).
fn refuse_while_deleting(pool: &PoolAccess) -> ApiResult<()> {
    if pool.state == "deleting" {
        return Err(pool_being_deleted());
    }
    Ok(())
}

fn pool_being_deleted() -> ApiError {
    ApiError::Conflict(
        "This pool is being deleted. Delete it again if the deletion was interrupted.".into(),
    )
}

async fn set_pool_paused(
    state: &AppState,
    user: &AuthUser,
    pool_id: &str,
    paused: bool,
) -> ApiResult<()> {
    pool_access(state, user, pool_id).await?;
    assert_pool_admin(state, user, pool_id).await?;
    sqlx::query(
        "UPDATE runner_pools SET paused=?,state=?,updated_at=? WHERE id=? AND state!='deleting'",
    )
    .bind(paused)
    .bind(if paused { "draining" } else { "active" })
    .bind(now_millis())
    .bind(pool_id)
    .execute(&state.database)
    .await?;
    if !paused {
        sqlx::query("UPDATE runner_pools SET provision_failure_count=0,provision_retry_at=NULL,provision_circuit_open=0 WHERE id=?")
            .bind(pool_id)
            .execute(&state.database)
            .await?;
    }
    if paused {
        let runners = runners_for_pool(state, pool_id).await?;
        let idle = runners
            .iter()
            .filter(|runner| !runner.busy)
            .collect::<Vec<_>>();
        remove_idle(state, user, &idle).await?;
    } else {
        reconcile_pool(state, user, pool_id).await?;
    }
    audit(
        state,
        user,
        if paused {
            "runner_pool.paused"
        } else {
            "runner_pool.resumed"
        },
        "runner_pool",
        Some(pool_id),
        json!({}),
    )
    .await?;
    Ok(())
}

/// The runner manager's runner list, opted in to a partial list: while a
/// provider cannot be asked (the Mac sleeps) the manager still lists the
/// others and names it in `unavailableProviders`. A manager answers a caller
/// that does not opt in with the old all-or-nothing list, so a caller that
/// cannot tell "out of sight" from "gone" never sees a partial one (#122).
/// A manager from before #122 ignores the parameter and fails the whole list
/// while Tart is down, which this handles as before.
const MANAGER_RUNNER_LIST: &str = "v1/runners?partial=true";

async fn reconcile_pool(state: &AppState, user: &AuthUser, pool_id: &str) -> ApiResult<Value> {
    let pool = pool_access(state, user, pool_id).await?;
    assert_pool_admin(state, user, pool_id).await?;
    let known = runners_for_pool(state, pool_id).await?;
    let managed = match manager_json(state, Method::GET, MANAGER_RUNNER_LIST, None).await {
        Ok(value) => value,
        Err(error) if known.iter().all(|runner| runner.container_id.is_none()) => {
            tracing::warn!(pool_id, error = ?error, "runner manager unavailable before first provision");
            json!({ "runners": [] })
        }
        Err(error) => return Err(error),
    };
    let states = managed
        .get("runners")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|runner| {
            Some((
                runner.get("id")?.as_str()?.to_owned(),
                runner.get("state")?.as_str()?.to_owned(),
            ))
        })
        .collect::<HashMap<_, _>>();
    // Providers the manager could not ask (the Mac sleeps). Their runners are
    // left out of the list because they could not be listed, not because they
    // are gone, so they are neither taken for failed nor removed (#122).
    let unavailable = managed
        .get("unavailableProviders")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(ToOwned::to_owned)
        .collect::<HashSet<_>>();
    let out_of_sight = |runner: &RunnerAccess| {
        runner.container_id.as_ref().is_some_and(|container_id| {
            unavailable.contains(&runner.provider) && !states.contains_key(container_id)
        })
    };
    for runner in &known {
        if out_of_sight(runner) {
            continue;
        }
        if let Some(container_id) = &runner.container_id {
            let docker_state = states
                .get(container_id)
                .map(String::as_str)
                .unwrap_or("missing");
            let status = match docker_state {
                "running" if runner.busy => "busy",
                "running" => "online",
                "paused" => "paused",
                "exited" | "dead" if runner.runner_status == "stopped" => "stopped",
                "exited" | "dead" | "missing" => "failed",
                other => other,
            };
            let heartbeat = now_millis();
            sqlx::query(
                "UPDATE runners SET status=?,last_heartbeat_at=?,updated_at=CASE WHEN status<>? THEN ? ELSE updated_at END WHERE id=? AND deleted_at IS NULL",
            )
                .bind(status)
                .bind(heartbeat)
                .bind(status)
                .bind(heartbeat)
                .bind(&runner.runner_id)
                .execute(&state.database)
                .await?;
        }
    }
    let failed = runners_for_pool(state, pool_id)
        .await?
        .into_iter()
        .filter(|runner| runner.runner_status == "failed" && !out_of_sight(runner))
        .collect::<Vec<_>>();
    let began = tokio::time::Instant::now();
    for runner in &failed {
        if began.elapsed() >= FAILED_REMOVALS_LIMIT {
            break;
        }
        delete_runner_resources(state, user, runner, Removal::Upkeep).await?;
    }
    let mut rotated = 0;
    if let Some(stale) = runners_for_pool(state, pool_id)
        .await?
        .into_iter()
        .find(|runner| {
            runner.ci_platform != "bitbucket"
                && !runner.busy
                && !runner.for_a_run
                && runner.configuration_version < pool.configuration_version
                && !out_of_sight(runner)
        })
    {
        rotated = remove_idle(state, user, &[&stale]).await?;
    }
    if pool.paused {
        let idle = runners_for_pool(state, pool_id)
            .await?
            .into_iter()
            .filter(|runner| {
                !runner.busy
                    && !runner.for_a_run
                    && active_status(&runner.runner_status)
                    && !out_of_sight(runner)
            })
            .collect::<Vec<_>>();
        let removed = remove_idle(state, user, &idle.iter().collect::<Vec<_>>()).await?;
        let active = runners_for_pool(state, pool_id)
            .await?
            .into_iter()
            .filter(|runner| active_status(&runner.runner_status))
            .count();
        sqlx::query(
            "UPDATE runner_pools SET state=?,updated_at=? WHERE id=? AND state!='deleting'",
        )
        .bind(if active == 0 { "paused" } else { "draining" })
        .bind(now_millis())
        .bind(pool_id)
        .execute(&state.database)
        .await?;
        return Ok(json!({
            "ok": true, "desired": pool.desired_count, "active": active,
            "provisioned": 0, "removed": removed,
        }));
    }
    let refreshed = runners_for_pool(state, pool_id).await?;
    // The desired count is of the plain runners. Those registered for one run
    // are the reconciler's to start and remove, and share the maximum (#409).
    let plain_desired = pool.desired_count as usize;
    let in_service = refreshed
        .iter()
        .filter(|runner| active_status(&runner.runner_status))
        .count();
    let plain = refreshed
        .iter()
        .filter(|runner| !runner.for_a_run && active_status(&runner.runner_status))
        .collect::<Vec<_>>();
    let missing = plain_desired
        .saturating_sub(plain.len())
        .min((pool.max_count as usize).saturating_sub(in_service));
    let mut provisioned = 0;
    let mut removed = 0;
    let mut handed_over = 0;
    // This action starts runners through the manager, on the host GridOps
    // runs on. With that host off it starts none: the reconciler places the
    // pool's runners on machines, and a pool without fleet execution is shown
    // as unable to run.
    let host_on = builtin_host_enabled(state).await;
    if missing > 0 {
        if starts_belong_to_reconciler(
            &json_array(&pool.providers),
            gitlab::pool_has_gitlab_targets(state, pool_id).await?,
        ) {
            handed_over = missing;
        } else if host_on {
            for _ in 0..missing {
                provision(state, user, pool_id, None).await?;
                provisioned += 1;
            }
        }
    } else if plain.len() > plain_desired {
        let count = plain.len() - plain_desired;
        let surplus = plain
            .into_iter()
            .filter(|runner| {
                runner.ci_platform != "bitbucket" && !runner.busy && !out_of_sight(runner)
            })
            .take(count)
            .collect::<Vec<_>>();
        removed = remove_idle(state, user, &surplus).await?;
    }
    let final_runners = runners_for_pool(state, pool_id).await?;
    let final_active = final_runners
        .iter()
        .filter(|runner| active_status(&runner.runner_status))
        .count();
    let final_plain = final_runners
        .iter()
        .filter(|runner| !runner.for_a_run && active_status(&runner.runner_status))
        .count();
    let outdated = final_runners
        .iter()
        .filter(|runner| runner.configuration_version < pool.configuration_version)
        .count();
    sqlx::query("UPDATE runner_pools SET state=?,updated_at=? WHERE id=? AND state!='deleting'")
        .bind(if outdated > 0 {
            "updating"
        } else if final_plain > plain_desired {
            "draining"
        } else {
            "active"
        })
        .bind(now_millis())
        .bind(pool_id)
        .execute(&state.database)
        .await?;
    gridops_core::builtin_host::sync_pool_states(&state.database)
        .await
        .map_err(ApiError::Internal)?;
    Ok(
        json!({ "ok": true, "desired": pool.desired_count, "active": final_active, "provisioned": provisioned, "handedToReconciler": handed_over, "removed": removed, "rotated": rotated, "outdated": outdated, "builtinRunnerHostOff": !host_on }),
    )
}

/// Why the API removes a runner.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Removal {
    /// Somebody deleted or rebuilt this runner, or deleted its pool: it is to
    /// stop, job or no job.
    Ordered,
    /// Pausing, scaling or reconciling a pool found it failed, outdated, idle
    /// or too many: a job that turns up on it is to finish (#421).
    Upkeep,
}

/// What came of a removal.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Ended {
    Removed,
    /// GitHub says that it is running a job, so it stays.
    HasAJob,
    /// GitHub did not say whether it has a job, so it stays, and the reconciler
    /// tries again (#452).
    Unconfirmed,
}

/// Removes idle runners for upkeep; how many went. GitHub may take long to fail, so
/// after the first one it says nothing about it is asked about no other: the
/// reconciler does the rest of them. Other platforms' runners it does not hold up.
async fn remove_idle(
    state: &AppState,
    user: &AuthUser,
    runners: &[&RunnerAccess],
) -> ApiResult<usize> {
    let mut removed = 0;
    let mut github_answers = true;
    for runner in runners {
        if runner.ci_platform == "github"
            && !github_answers
            && may_have_a_job(&state.database, &runner.runner_id).await?
        {
            continue;
        }
        match delete_runner_resources(state, user, runner, Removal::Upkeep).await? {
            Ended::Removed => removed += 1,
            Ended::HasAJob => {}
            Ended::Unconfirmed => github_answers = false,
        }
    }
    Ok(removed)
}

/// How long a pool action spends on removing failed runners. The request may last
/// 30 seconds, and the reconciler removes the rest.
const FAILED_REMOVALS_LIMIT: Duration = Duration::from_secs(10);

/// How long GitHub may take to remove a registration.
const DEREGISTRATION_LIMIT: Duration = Duration::from_secs(5);

async fn delete_runner_resources(
    state: &AppState,
    user: &AuthUser,
    runner: &RunnerAccess,
    removal: Removal,
) -> ApiResult<Ended> {
    // The GitHub registration that was found and removed.
    let mut removed: Option<i64> = None;
    let registration = UnwantedRegistration {
        runner_id: &runner.runner_id,
        runner_name: &runner.runner_name,
        installation_id: runner.installation_id,
        owner: runner
            .repository_owner
            .as_deref()
            .unwrap_or(&runner.account_login),
        repository: runner.repository_name.as_deref(),
        github_runner_id: runner.github_runner_id,
    };
    // Each platform removes its own registration first, and the event below
    // names only that platform's cleanup.
    let (cleanup_key, cleanup_error, deferred_note) = match runner.ci_platform.as_str() {
        "github" => {
            // As the note is before GitHub is asked: see where it is deleted.
            let noted: Option<i64> =
                sqlx::query_scalar("SELECT updated_at FROM github_runner_cleanup WHERE id=?")
                    .bind(&runner.runner_id)
                    .fetch_optional(&state.database)
                    .await?;
            let github_cleanup = if removal == Removal::Ordered
                || !may_have_a_job(&state.database, &runner.runner_id).await?
            {
                remove_from_github(state, user, &registration).await
            } else {
                match deregister_from_github(state, user, &registration).await {
                    Ok(Deregistered::Gone(id)) => Ok(id),
                    Ok(Deregistered::HasAJob) => {
                        tracing::info!(runner_id = %runner.runner_id, "GitHub says the runner is running a job; keeping it");
                        sqlx::query(
                            "UPDATE runners SET busy=1,status='busy',updated_at=? WHERE id=? AND deleted_at IS NULL",
                        )
                        .bind(now_millis())
                        .bind(&runner.runner_id)
                        .execute(&state.database)
                        .await?;
                        keep_registration(state, &runner.runner_id).await?;
                        return Ok(Ended::HasAJob);
                    }
                    Err(error) => {
                        tracing::warn!(runner_id = %runner.runner_id, error = ?error, "GitHub did not confirm that a runner has no job; keeping it");
                        keep_registration(state, &runner.runner_id).await?;
                        return Ok(Ended::Unconfirmed);
                    }
                }
            };
            removed = *github_cleanup.as_ref().unwrap_or(&None);
            let github_cleanup_error = github_cleanup
                .err()
                .map(|error| error.to_string().chars().take(2_000).collect::<String>());
            if let Some(error) = &github_cleanup_error {
                tracing::warn!(runner_id = %runner.runner_id, error, "GitHub runner cleanup deferred");
                let now = now_millis();
                sqlx::query(
                    r#"INSERT INTO github_runner_cleanup (
                      id,installation_id,target_owner,target_repository,github_runner_id,runner_name,
                      attempts,last_error,next_attempt_at,created_at,updated_at
                    ) VALUES (?,?,?,?,?,?,0,?,?,?,?) ON CONFLICT(id) DO UPDATE SET
                      installation_id=excluded.installation_id,target_owner=excluded.target_owner,
                      target_repository=excluded.target_repository,
                      github_runner_id=COALESCE(excluded.github_runner_id,github_runner_cleanup.github_runner_id),
                      runner_name=excluded.runner_name,last_error=excluded.last_error,
                      next_attempt_at=excluded.next_attempt_at,updated_at=excluded.updated_at"#,
                )
                .bind(&runner.runner_id)
                .bind(runner.installation_id)
                .bind(
                    runner
                        .repository_owner
                        .as_deref()
                        .unwrap_or(&runner.account_login),
                )
                .bind(&runner.repository_name)
                .bind(runner.github_runner_id)
                .bind(&runner.runner_name)
                .bind(error)
                .bind(now)
                .bind(now)
                .bind(now)
                .execute(&state.database)
                .await?;
            } else {
                // One written or renewed since asks for another look: the runner may
                // have registered itself after this one (#480).
                sqlx::query("DELETE FROM github_runner_cleanup WHERE id=? AND updated_at=?")
                    .bind(&runner.runner_id)
                    .bind(noted)
                    .execute(&state.database)
                    .await?;
            }
            (
                "githubCleanup",
                github_cleanup_error,
                "GitHub cleanup will retry",
            )
        }
        "bitbucket" => {
            if let Err(error) = cleanup_bitbucket_runner(state, runner).await {
                let error = error.to_string().chars().take(2_000).collect::<String>();
                return Err(ApiError::ServiceUnavailable(format!(
                    "Bitbucket runner cleanup failed; the local runner was left intact: {error}"
                )));
            }
            sqlx::query("DELETE FROM github_runner_cleanup WHERE id=?")
                .bind(&runner.runner_id)
                .execute(&state.database)
                .await?;
            ("githubCleanup", None, "")
        }
        // D17: GitLab being unreachable never fails a delete. A runner that
        // could not be removed at GitLab is left for #139's orphan sweep.
        "gitlab" => (
            "gitlabCleanup",
            gitlab::cleanup_gitlab_runner(state, runner).await,
            "its GitLab registration is left for the orphan sweep",
        ),
        other => {
            return Err(ApiError::Internal(anyhow::anyhow!(
                "runner {} has an unknown CI platform {other:?}",
                runner.runner_id
            )));
        }
    };
    // Only now: one that stays writes more.
    if runner.container_id.is_some()
        && let Err(error) = archive_runner_logs(state, runner).await
    {
        tracing::warn!(runner_id = %runner.runner_id, error = ?error, "could not archive runner logs");
    }
    if let Some(container_id) = &runner.container_id {
        if let Err(error) = manager_json(
            state,
            Method::DELETE,
            &format!("v1/runners/{container_id}"),
            None,
        )
        .await
        {
            if !matches!(error, ApiError::NotFound(_)) {
                return Err(error);
            }
        }
        // A persistent runner registers itself, some seconds after its container
        // started: if none was found above, maybe since. Now it can't any more, so
        // the reconciler looks for it once more (#412).
        if runner.ci_platform == "github" && removed.is_none() {
            remove_registration(&state.database, &registration).await?;
        }
    }
    let now = now_millis();
    let mut tx = state.database.begin_with("BEGIN IMMEDIATE").await?;
    // Not if a start has saved a container or a registration since `runner` was
    // read: those were not removed above (#412).
    let deleted = sqlx::query(
        "UPDATE runners SET status='deleted',busy=0,deleted_at=?,updated_at=?,
                github_runner_id=COALESCE(github_runner_id,?) WHERE id=?
           AND (deleted_at IS NOT NULL
                OR (container_id IS ? AND github_runner_id IS ? AND gitlab_runner_id IS ?))",
    )
    .bind(now)
    .bind(now)
    .bind(removed)
    .bind(&runner.runner_id)
    .bind(&runner.container_id)
    .bind(runner.github_runner_id)
    .bind(runner.gitlab_runner_id)
    .execute(&mut *tx)
    .await?;
    if deleted.rows_affected() == 0 {
        tx.rollback().await?;
        return match runner_access(state, user, &runner.runner_id).await {
            Ok(changed) => Box::pin(delete_runner_resources(state, user, &changed, removal)).await,
            // Its pool was deleted, and the row with it.
            Err(ApiError::NotFound(_)) => Ok(Ended::Removed),
            Err(error) => Err(error),
        };
    }
    gridops_core::fleet::service::cancel_request_of_runner_in(&mut tx, &runner.runner_id)
        .await
        .map_err(|error| ApiError::Internal(error.into()))?;
    tx.commit().await?;
    sqlx::query("INSERT INTO runner_events (id,runner_id,pool_id,level,event,message,metadata,created_at) VALUES (?,?,?,?, 'Runner deleted',?,?,?)")
        .bind(uuid::Uuid::new_v4().to_string()).bind(&runner.runner_id).bind(&runner.pool_id)
        .bind(if cleanup_error.is_some() { "warn" } else { "info" })
        .bind(if cleanup_error.is_some() {
            format!("{} was removed locally; {deferred_note}", runner.runner_name)
        } else {
            format!("{} was removed", runner.runner_name)
        })
        .bind(Value::Object(serde_json::Map::from_iter([
            (
                cleanup_key.to_owned(),
                json!(if cleanup_error.is_some() { "deferred" } else { "complete" }),
            ),
            ("error".to_owned(), json!(cleanup_error)),
            // Read by `OPEN_JOB_NAMES_PLACEMENT_RUNNER` (#421).
            ("ordered".to_owned(), json!(removal == Removal::Ordered)),
        ])).to_string())
        .bind(now).execute(&state.database).await?;
    Ok(Ended::Removed)
}

/// Removes the registration from GitHub now; answers its id if there was one.
async fn remove_from_github(
    state: &AppState,
    user: &AuthUser,
    registration: &UnwantedRegistration<'_>,
) -> ApiResult<Option<i64>> {
    in_time(async {
        let token = control_token(state, &user.id, registration.installation_id).await?;
        remove_registration_now(&state.github, &token, registration)
            .await
            .map_err(ApiError::Internal)
    })
    .await
}

/// Removes the registration of a runner that must not lose a job, or says that it
/// has one.
async fn deregister_from_github(
    state: &AppState,
    user: &AuthUser,
    registration: &UnwantedRegistration<'_>,
) -> ApiResult<Deregistered> {
    in_time(async {
        let token = control_token(state, &user.id, registration.installation_id).await?;
        deregister_idle(&state.github, &token, registration)
            .await
            .map_err(ApiError::Internal)
    })
    .await
}

/// An earlier try to remove the runner may have left word to remove its
/// registration. It stays in service, so that is not to be done.
async fn keep_registration(state: &AppState, runner_id: &str) -> ApiResult<()> {
    sqlx::query(
        "DELETE FROM github_runner_cleanup
          WHERE id=?1 AND EXISTS (SELECT 1 FROM runners WHERE id=?1 AND deleted_at IS NULL)",
    )
    .bind(runner_id)
    .execute(&state.database)
    .await?;
    Ok(())
}

/// What GitHub answers within [`DEREGISTRATION_LIMIT`].
async fn in_time<T>(answer: impl Future<Output = ApiResult<T>>) -> ApiResult<T> {
    tokio::time::timeout(DEREGISTRATION_LIMIT, answer)
        .await
        .unwrap_or_else(|_| {
            Err(ApiError::Internal(anyhow::anyhow!(
                "GitHub gave no answer in time"
            )))
        })
}

async fn cleanup_bitbucket_runner(state: &AppState, runner: &RunnerAccess) -> ApiResult<()> {
    let connection_id = runner.bitbucket_connection_id.as_deref().ok_or_else(|| {
        ApiError::Internal(anyhow::anyhow!(
            "Bitbucket runner is missing its connection."
        ))
    })?;
    let runner_uuid = runner.bitbucket_runner_uuid.as_deref().ok_or_else(|| {
        ApiError::Internal(anyhow::anyhow!(
            "Bitbucket runner is missing its remote identity."
        ))
    })?;
    let connection = sqlx::query_as::<_, BitbucketPoolConnection>(
        "SELECT id,workspace,workspace_uuid,access_token_key FROM bitbucket_connections WHERE id=?",
    )
    .bind(connection_id)
    .fetch_optional(&state.database)
    .await?
    .ok_or_else(|| ApiError::NotFound("Bitbucket workspace connection no longer exists.".into()))?;
    let access_token = state
        .runtime_secret(&connection.access_token_key)
        .await
        .map_err(ApiError::Internal)?
        .ok_or_else(|| {
            ApiError::Internal(anyhow::anyhow!(
                "Bitbucket workspace credentials are unavailable."
            ))
        })?;
    state
        .bitbucket
        .delete_runner(
            &gridops_core::BitbucketRunnerTarget::Workspace {
                workspace: connection.workspace,
            },
            &access_token,
            runner_uuid,
        )
        .await
        .map_err(ApiError::Internal)
}

async fn pool_access(state: &AppState, user: &AuthUser, pool_id: &str) -> ApiResult<PoolAccess> {
    sqlx::query_as::<_, PoolAccess>(
        r#"SELECT p.installation_id,
      CASE WHEN NOT EXISTS (
        SELECT 1 FROM runner_pool_installations mapped WHERE mapped.pool_id=p.id
          AND NOT EXISTS (SELECT 1 FROM user_installations manage
            WHERE manage.user_id=? AND manage.installation_id=mapped.installation_id
              AND manage.permission='admin')
      ) THEN 'admin' ELSE 'read' END AS installation_permission,
      i.account_login,
      p.repository_id,repo.owner AS repository_owner,repo.name AS repository_name,p.name,p.scope,
      p.mode,p.provider,p.providers,p.labels,p.image,p.docker_image,p.tart_image,p.macos_runtime,
      p.desired_count,p.min_count,p.max_count,
      CAST(p.cpu_limit AS REAL) AS cpu_limit,p.memory_limit_mb,
      p.runner_group_id,p.run_untagged,p.choose_first,p.choose_last,p.per_run_runners,p.ephemeral,p.paused,p.state,p.autoscaling_enabled,EXISTS (SELECT 1 FROM runner_pool_exclusive_labels exclusive WHERE exclusive.pool_id=p.id) AS exclusive_labels,p.queue_scale_factor,
      p.idle_timeout_minutes,p.configuration_version,p.provision_failure_count,
      p.provision_retry_at,p.provision_circuit_open,
      (SELECT w.reason FROM runner_pool_waits w WHERE w.pool_id=p.id AND p.state IN ('waiting','provider-unavailable')) AS provision_wait_reason
      FROM runner_pools p JOIN installations i ON i.id=p.installation_id
      LEFT JOIN repositories repo ON repo.id=p.repository_id
      WHERE p.id=?
        AND EXISTS (SELECT 1 FROM runner_pool_installations mapped WHERE mapped.pool_id=p.id)
        AND NOT EXISTS (
          SELECT 1 FROM runner_pool_installations mapped WHERE mapped.pool_id=p.id
            AND NOT EXISTS (SELECT 1 FROM user_installations access
              WHERE access.user_id=? AND access.installation_id=mapped.installation_id)
        )"#,
    )
    .bind(&user.id)
    .bind(pool_id)
    .bind(&user.id)
    .fetch_optional(&state.database)
    .await?
    .ok_or_else(|| ApiError::NotFound("Runner pool does not exist or is not accessible.".into()))
}

async fn runner_access(
    state: &AppState,
    user: &AuthUser,
    runner_id: &str,
) -> ApiResult<RunnerAccess> {
    sqlx::query_as::<_, RunnerAccess>(r#"SELECT r.id AS runner_id,r.name AS runner_name,r.container_id,
      r.github_runner_id,r.ci_platform,r.bitbucket_connection_id,r.bitbucket_runner_uuid,r.gitlab_connection_id,r.gitlab_runner_id,r.provider,r.status AS runner_status,r.busy,r.ephemeral,r.configuration_version,
      r.last_job_id,p.id AS pool_id,p.name AS pool_name,
      COALESCE(repo.installation_id,p.installation_id) AS installation_id,
      COALESCE(target_installation.account_login,primary_installation.account_login) AS account_login,
      r.target_repository_id,r.target_run_id IS NOT NULL AS for_a_run,
      repo.owner AS repository_owner,repo.name AS repository_name FROM runners r
      JOIN runner_pools p ON p.id=r.pool_id
      JOIN installations primary_installation ON primary_installation.id=p.installation_id
      LEFT JOIN repositories repo ON repo.id=r.target_repository_id
      LEFT JOIN installations target_installation ON target_installation.id=repo.installation_id
      WHERE r.id=? AND r.deleted_at IS NULL
        AND EXISTS (SELECT 1 FROM runner_pool_installations mapped WHERE mapped.pool_id=p.id)
        AND NOT EXISTS (
          SELECT 1 FROM runner_pool_installations mapped WHERE mapped.pool_id=p.id
            AND NOT EXISTS (SELECT 1 FROM user_installations access
              WHERE access.user_id=? AND access.installation_id=mapped.installation_id)
        )"#)
        .bind(runner_id).bind(&user.id).fetch_optional(&state.database).await?
        .ok_or_else(|| ApiError::NotFound("Runner does not exist or is not accessible.".into()))
}

async fn runners_for_pool(state: &AppState, pool_id: &str) -> ApiResult<Vec<RunnerAccess>> {
    Ok(sqlx::query_as::<_, RunnerAccess>(r#"SELECT r.id AS runner_id,r.name AS runner_name,r.container_id,
      r.github_runner_id,r.ci_platform,r.bitbucket_connection_id,r.bitbucket_runner_uuid,r.gitlab_connection_id,r.gitlab_runner_id,r.provider,r.status AS runner_status,r.busy,r.ephemeral,r.configuration_version,
      r.last_job_id,p.id AS pool_id,p.name AS pool_name,
      COALESCE(repo.installation_id,p.installation_id) AS installation_id,
      COALESCE(target_installation.account_login,primary_installation.account_login) AS account_login,
      r.target_repository_id,r.target_run_id IS NOT NULL AS for_a_run,
      repo.owner AS repository_owner,repo.name AS repository_name FROM runners r
      JOIN runner_pools p ON p.id=r.pool_id
      JOIN installations primary_installation ON primary_installation.id=p.installation_id
      LEFT JOIN repositories repo ON repo.id=r.target_repository_id
      LEFT JOIN installations target_installation ON target_installation.id=repo.installation_id
      WHERE p.id=? AND r.deleted_at IS NULL ORDER BY r.created_at DESC"#)
        .bind(pool_id).fetch_all(&state.database).await?)
}

async fn manager_json(
    state: &AppState,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> ApiResult<Value> {
    let token = state.manager_token().ok_or_else(|| {
        ApiError::ServiceUnavailable("Runner manager authentication is not configured.".into())
    })?;
    let mut request = state
        .http
        .request(method, state.manager_url(path).map_err(ApiError::Internal)?)
        .bearer_auth(token);
    if let Some(body) = body {
        request = request.json(&body);
    }
    let response = request.send().await?;
    let status = response.status();
    let text = response.text().await?;
    if !status.is_success() {
        let message = tart_agent_unavailable_message(path, status, &text)
            .or_else(|| {
                serde_json::from_str::<Value>(&text).ok().and_then(|value| {
                    value
                        .get("error")
                        .and_then(Value::as_str)
                        .map(ToOwned::to_owned)
                })
            })
            .unwrap_or_else(|| format!("Runner manager request failed ({status})."));
        return Err(if status == StatusCode::NOT_FOUND {
            ApiError::NotFound(message)
        } else if matches!(status, StatusCode::CONFLICT | StatusCode::TOO_MANY_REQUESTS) {
            ApiError::Conflict(message)
        } else {
            ApiError::ServiceUnavailable(message)
        });
    }
    serde_json::from_str(&text).map_err(|error| ApiError::Internal(error.into()))
}

async fn reserve_runner_capacity(
    state: &AppState,
    runner_id: &str,
    pool_id: &str,
    provider: &str,
    runtime: &str,
    cpu_limit: f64,
    memory_limit_mb: i64,
) -> ApiResult<String> {
    // No reconciler pass: a start from here does not join the line for the
    // Tart host's VM slots, and is refused while a pool waits for one.
    let response = manager_json(
        state,
        Method::POST,
        "v1/admissions",
        Some(json!({
            "runnerId": runner_id,
            "poolId": pool_id,
            "provider": provider,
            "runtime": runtime,
            "cpuLimit": cpu_limit,
            "memoryLimitMb": memory_limit_mb,
        })),
    )
    .await?;
    response
        .get("leaseId")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        .ok_or_else(|| {
            ApiError::ServiceUnavailable(
                "Runner manager returned an invalid capacity reservation.".into(),
            )
        })
}

async fn release_runner_capacity(state: &AppState, lease_id: &str) {
    if let Err(error) = manager_json(
        state,
        Method::DELETE,
        &format!("v1/admissions/{lease_id}"),
        None,
    )
    .await
    {
        tracing::warn!(lease_id, error = ?error, "could not release runner capacity reservation");
    }
}

/// What a start made for a runner that was deleted meanwhile, as far as the
/// start knows.
struct DeletedStart<'a> {
    pool: &'a PoolAccess,
    runner_id: &'a str,
    runner_name: &'a str,
    provider: &'a str,
    repository: Option<&'a RepositoryCapacity>,
    /// Not known for a persistent runner, which registers itself.
    github_runner_id: Option<i64>,
    /// The connection of a Bitbucket runner; any other is GitHub's.
    bitbucket: Option<&'a BitbucketPoolConnection>,
    bitbucket_runner_uuid: Option<&'a str>,
}

/// Removes what a start made for a runner that is deleted (#412), as the
/// reconciler's `undo_start` does: the container first, since a persistent
/// runner registers itself from inside it, then the registration. What can't be
/// removed is logged. GitHub's registration is left to the reconciler, which
/// tries until it is gone, and removed here only if that can't be noted. A
/// container that stayed goes with the reconciler's retry too, or exits once the
/// registration is gone, and its clean-up of stopped containers takes it. Nothing
/// tries again for Bitbucket.
async fn undo_start(state: &AppState, user: &AuthUser, start: &DeletedStart<'_>) {
    let runner_id = start.runner_id;
    tracing::info!(runner_id, "undoing the start of a runner deleted meanwhile");
    if let Err(error) = remove_container_of(state, runner_id, start.provider).await {
        tracing::error!(runner_id, error = ?error, "could not remove the container of a runner deleted during its start; it goes with its registration, or once it has exited");
    }
    let removed = match (start.bitbucket, start.bitbucket_runner_uuid) {
        (Some(connection), Some(runner_uuid)) => {
            remove_bitbucket_registration(state, connection, runner_uuid).await
        }
        // It was never registered.
        (Some(_), None) => Ok(()),
        (None, _) => {
            let (installation_id, owner) = match start.repository {
                Some(repository) => (repository.installation_id, &repository.owner),
                None => (start.pool.installation_id, &start.pool.account_login),
            };
            let registration = UnwantedRegistration {
                runner_id,
                runner_name: start.runner_name,
                installation_id,
                owner,
                repository: start.repository.map(|repository| &*repository.name),
                github_runner_id: start.github_runner_id,
            };
            match remove_registration(&state.database, &registration).await {
                Ok(()) => Ok(()),
                // Nothing else knows of it.
                Err(error) => {
                    tracing::warn!(runner_id, error = ?error, "could not note a GitHub registration to remove; removing it now");
                    remove_from_github(state, user, &registration)
                        .await
                        .map(drop)
                }
            }
        }
    };
    if let Err(error) = removed {
        tracing::error!(runner_id, error = ?error, "could not remove the registration of a runner deleted during its start");
    }
}

/// Removes the container or VM the manager has for a runner, if it has one. It
/// is found by the runner's id, since a start that failed may have made one all
/// the same.
async fn remove_container_of(state: &AppState, runner_id: &str, provider: &str) -> ApiResult<()> {
    let managed = manager_json(state, Method::GET, MANAGER_RUNNER_LIST, None).await?;
    let list = |key: &str| managed.get(key).and_then(Value::as_array);
    let container = list("runners")
        .into_iter()
        .flatten()
        .find(|runner| {
            runner
                .pointer("/labels/io.gridops.runner-id")
                .and_then(Value::as_str)
                == Some(runner_id)
        })
        .and_then(|runner| runner.get("id")?.as_str());
    let Some(container) = container else {
        let out_of_sight = list("unavailableProviders")
            .is_some_and(|unavailable| unavailable.iter().any(|name| name == provider));
        return if out_of_sight {
            Err(ApiError::ServiceUnavailable(format!(
                "The runner manager could not ask {provider} for this runner."
            )))
        } else {
            Ok(())
        };
    };
    let path = format!("v1/runners/{container}");
    match manager_json(state, Method::DELETE, &path, None).await {
        Ok(_) | Err(ApiError::NotFound(_)) => Ok(()),
        Err(error) => Err(error),
    }
}

async fn remove_bitbucket_registration(
    state: &AppState,
    connection: &BitbucketPoolConnection,
    runner_uuid: &str,
) -> ApiResult<()> {
    let access_token = state
        .runtime_secret(&connection.access_token_key)
        .await
        .map_err(ApiError::Internal)?
        .ok_or_else(|| {
            ApiError::Internal(anyhow::anyhow!(
                "Bitbucket workspace credentials are unavailable."
            ))
        })?;
    let target = gridops_core::BitbucketRunnerTarget::Workspace {
        workspace: connection.workspace.clone(),
    };
    state
        .bitbucket
        .delete_runner(&target, &access_token, runner_uuid)
        .await
        .map_err(ApiError::Internal)
}

async fn manager_text(state: &AppState, path: &str) -> ApiResult<String> {
    Ok(manager_get(state, path).await?.text().await?)
}

async fn manager_get(state: &AppState, path: &str) -> ApiResult<reqwest::Response> {
    let token = state.manager_token().ok_or_else(|| {
        ApiError::ServiceUnavailable("Runner manager authentication is not configured.".into())
    })?;
    let response = state
        .http
        .get(state.manager_url(path).map_err(ApiError::Internal)?)
        .bearer_auth(token)
        .send()
        .await?;
    let status = response.status();
    if !status.is_success() {
        let text = response.text().await.unwrap_or_default();
        return Err(ApiError::ServiceUnavailable(
            tart_agent_unavailable_message(path, status, &text).unwrap_or_else(|| {
                format!(
                    "Runner manager request failed ({status}): {}",
                    text.chars().take(300).collect::<String>()
                )
            }),
        ));
    }
    Ok(response)
}

/// What a user is told when the runner manager could not pass a request on
/// to the Tart agent (`tart_agent_unavailable`, as when the Mac sleeps).
const TART_AGENT_UNAVAILABLE_MESSAGE: &str =
    "Tart agent is unavailable: it could not be reached or stopped answering.";

/// The fixed message for a manager error `text` with code
/// `tart_agent_unavailable`, or `None` for any other answer. Every manager
/// call (`manager_json`, `manager_get`) passes its error through this: what
/// the manager says reaches the API's answers, runner failure reasons and
/// events, and a manager from before round 3 of #122 names the agent's
/// internal URL there, so its words go to the log only.
fn tart_agent_unavailable_message(path: &str, status: StatusCode, text: &str) -> Option<String> {
    let value = serde_json::from_str::<Value>(text).ok()?;
    if value.get("code").and_then(Value::as_str) != Some("tart_agent_unavailable") {
        return None;
    }
    let detail = value
        .get("error")
        .and_then(Value::as_str)
        .unwrap_or_default();
    tracing::warn!(path, %status, detail, "the runner manager could not reach the Tart agent");
    Some(TART_AGENT_UNAVAILABLE_MESSAGE.to_owned())
}

async fn archive_runner_logs(state: &AppState, runner: &RunnerAccess) -> ApiResult<Option<String>> {
    let Some(container_id) = runner.container_id.as_deref() else {
        return Ok(None);
    };
    if let Some(id) = sqlx::query_scalar::<_, String>(
        "SELECT id FROM log_streams WHERE runner_id=? AND source=? AND complete=1 ORDER BY created_at DESC LIMIT 1",
    )
    .bind(&runner.runner_id)
    .bind(&runner.provider)
    .fetch_optional(&state.database)
    .await?
    {
        return Ok(Some(id));
    }

    tokio::fs::create_dir_all(state.config.log_directory())
        .await
        .map_err(|error| ApiError::Internal(error.into()))?;
    let stream_id = uuid::Uuid::new_v4().to_string();
    let filename = format!("{stream_id}.log");
    let path = safe_log_path(state, &filename)?;
    let response = manager_get(
        state,
        &format!("v1/runners/{container_id}/logs?tail=100000"),
    )
    .await?;
    let write_result = async {
        let mut file = tokio::fs::File::create(&path)
            .await
            .map_err(|error| ApiError::Internal(error.into()))?;
        let mut stream = response.bytes_stream();
        let mut checksum = Sha256::new();
        let mut size_bytes = 0_i64;
        while let Some(chunk) = stream.next().await {
            let chunk = chunk?;
            let remaining = usize::try_from(MAX_ARCHIVED_LOG_BYTES - size_bytes).unwrap_or(0);
            if remaining == 0 {
                break;
            }
            let retained = &chunk[..chunk.len().min(remaining)];
            checksum.update(retained);
            size_bytes =
                size_bytes.saturating_add(i64::try_from(retained.len()).unwrap_or(i64::MAX));
            file.write_all(retained)
                .await
                .map_err(|error| ApiError::Internal(error.into()))?;
        }
        file.flush()
            .await
            .map_err(|error| ApiError::Internal(error.into()))?;
        ApiResult::<(i64, String)>::Ok((size_bytes, hex::encode(checksum.finalize())))
    }
    .await;
    let (size_bytes, checksum) = match write_result {
        Ok(result) => result,
        Err(error) => {
            let _ = tokio::fs::remove_file(&path).await;
            return Err(error);
        }
    };
    let now = now_millis();
    let retention_days = setting_i64_value(state, "logRetentionDays", 30).await;
    let repository = runner
        .repository_owner
        .as_ref()
        .zip(runner.repository_name.as_ref())
        .map(|(owner, repository)| format!("{owner}/{repository}"));
    let inserted = sqlx::query(
        r#"INSERT INTO log_streams (
          id,runner_id,job_id,installation_id,runner_name,pool_name,repository,source,path,
          size_bytes,complete,checksum,expires_at,created_at,updated_at
        ) VALUES (?,?,?,?,?,?,?,?,?, ?,1,?,?,?,?)"#,
    )
    .bind(&stream_id)
    .bind(&runner.runner_id)
    .bind(runner.last_job_id)
    .bind(runner.installation_id)
    .bind(&runner.runner_name)
    .bind(&runner.pool_name)
    .bind(repository)
    .bind(&runner.provider)
    .bind(&filename)
    .bind(size_bytes)
    .bind(checksum)
    .bind(now + retention_days * 86_400_000)
    .bind(now)
    .bind(now)
    .execute(&state.database)
    .await;
    if let Err(error) = inserted {
        let _ = tokio::fs::remove_file(&path).await;
        return Err(error.into());
    }
    Ok(Some(stream_id))
}

fn safe_log_path(state: &AppState, filename: &str) -> ApiResult<PathBuf> {
    let candidate = FilePath::new(filename);
    if candidate.is_absolute()
        || candidate.components().count() != 1
        || candidate.file_name().and_then(|value| value.to_str()) != Some(filename)
        || filename.len() > 128
        || !filename
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    {
        return Err(ApiError::BadRequest("Archived log path is invalid.".into()));
    }
    Ok(state.config.log_directory().join(filename))
}

async fn configuration(state: &AppState) -> ApiResult<ConfigurationState> {
    Ok(ConfigurationState {
        github_oauth: state
            .github_oauth_credentials()
            .await
            .map_err(ApiError::Internal)?
            .is_some(),
        github_app_control: state
            .github_app_credentials()
            .await
            .map_err(ApiError::Internal)?
            .is_some(),
        webhook_active: state.config.webhook_delivery_active(),
        webhook_verification: state
            .github_webhook_secret()
            .await
            .map_err(ApiError::Internal)?
            .is_some(),
        secure_storage: state.config.session_secret().is_some()
            && state.config.encryption_key().is_some(),
        runner_manager: state.config.manager_token().is_some(),
        installation_tokens: state
            .github_app_credentials()
            .await
            .map_err(ApiError::Internal)?
            .is_some(),
        callback_url: state
            .config
            .base_url()
            .join("/auth/github/callback")
            .map_or_else(|_| "/auth/github/callback".into(), |url| url.to_string()),
        webhook_url: effective_webhook_url(
            state.config.base_url(),
            state.config.github_webhook_url(),
        ),
    })
}

fn effective_webhook_url(base_url: &url::Url, override_url: Option<&url::Url>) -> String {
    override_url.cloned().map_or_else(
        || public_webhook_url(base_url, "/api/webhooks/github"),
        |url| url.to_string(),
    )
}

/// The public URL a platform delivers its webhooks to: `path` on the
/// configured base URL. GitHub's can be overridden (`effective_webhook_url`);
/// GitLab's (`/api/v1/webhooks/gitlab`) can't.
fn public_webhook_url(base_url: &url::Url, path: &str) -> String {
    base_url
        .join(path)
        .map_or_else(|_| path.to_owned(), |url| url.to_string())
}

fn workflow_run_json(row: &sqlx::sqlite::SqliteRow, system_admin: bool) -> Value {
    json!({
        "id": row.get::<i64,_>("id"), "workflowName": row.get::<String,_>("workflow_name"), "runNumber": row.get::<i64,_>("run_number"),
        "runAttempt": row.get::<i64,_>("run_attempt"), "event": row.get::<String,_>("event"), "status": row.get::<String,_>("status"),
        "conclusion": row.try_get::<Option<String>,_>("conclusion").ok().flatten(), "headBranch": row.try_get::<Option<String>,_>("head_branch").ok().flatten(),
        "headSha": row.get::<String,_>("head_sha"), "actorLogin": row.try_get::<Option<String>,_>("actor_login").ok().flatten(),
        "htmlUrl": row.get::<String,_>("html_url"), "startedAt": iso_optional(row.try_get::<Option<i64>,_>("started_at").ok().flatten()),
        "completedAt": iso_optional(row.try_get::<Option<i64>,_>("completed_at").ok().flatten()), "createdAt": iso(row.get::<i64,_>("github_created_at")),
        "repository": row.get::<String,_>("full_name"), "jobCount": row.get::<i64,_>("job_count"),
        "activeJobs": row.get::<i64,_>("active_jobs"), "failedJobs": row.get::<i64,_>("failed_jobs"),
        "waitingJobs": row.get::<i64,_>("waiting_jobs"),
        "canManage": system_admin || row.get::<String,_>("installation_permission") == "admin",
        "prioritised": row.try_get::<bool,_>("prioritised").unwrap_or(false),
    })
}

/// The pools that could take a queued job, with their runner counts.
const QUEUED_JOB_POOLS: &str = r#"SELECT p.id,p.name,p.labels,p.providers,EXISTS (SELECT 1 FROM runner_pool_exclusive_labels exclusive WHERE exclusive.pool_id=p.id) AS exclusive_labels,p.paused,p.provision_circuit_open,p.max_count,
          (SELECT json_group_array(json_array(fp.execution_os,fp.architecture,fp.placement))
            FROM pool_execution_profiles fp
            WHERE fp.pool_id=p.id AND fp.enabled=1 AND fp.archived_at IS NULL) AS platforms,
          COUNT(CASE WHEN r.status IN ('starting','online','idle','busy','paused','stopped') THEN 1 END) AS active_runners,
          COUNT(CASE WHEN r.busy=1 THEN 1 END) AS busy_runners
          FROM runner_pools p
          LEFT JOIN runners r ON r.pool_id=p.id AND r.deleted_at IS NULL
          WHERE (
            EXISTS (SELECT 1 FROM runner_pool_repositories membership
              WHERE membership.pool_id=p.id AND membership.repository_id=?)
            OR p.repository_id=?
            OR (p.scope='organization' AND p.installation_id=?)
          )
          AND EXISTS (SELECT 1 FROM runner_pool_installations mapped WHERE mapped.pool_id=p.id)
          AND NOT EXISTS (
            SELECT 1 FROM runner_pool_installations mapped WHERE mapped.pool_id=p.id
              AND NOT EXISTS (SELECT 1 FROM user_installations access
                WHERE access.user_id=? AND access.installation_id=mapped.installation_id)
          )
          GROUP BY p.id ORDER BY p.name"#;

/// What a run's page says about a queued job: each pool assigned to its
/// repository that the viewer can see, and whether it will run the job. Which
/// pool runs it is not decided here: `waiting` is the job's entry in
/// [`gridops_core::waiting_job_pools`], the rule the Overview and the scaler
/// use, so the run page can't call a pool ready while the Overview counts the
/// job as unmatched. A pool's status is one of:
///
/// - `paused`: the pool is paused.
/// - `incompatible`: it can't run the job's labels.
/// - `manual`: it can run the job but is in manual mode, so nothing starts a
///   runner for it; the job waits for one of the pool's own runners, and one
///   that asks for its run's label (#409) for autoscaling to be turned on.
/// - `circuit_open`: its provisioning circuit is open.
/// - `ready`: it owns the job and has room to start or free a runner for it.
/// - `at_capacity`: it can run the job but has used up its room (`max_count`
///   less busy runners) on older jobs.
/// - `standby`: it can run the job and has room, but an earlier pool owns it.
///
/// `owner` marks the pool the Overview counts the job under.
async fn diagnose_queued_job(
    state: &AppState,
    user: &AuthUser,
    repository_id: i64,
    installation_id: i64,
    requested: &gridops_core::per_run::RequestedLabels,
    waiting: Option<&gridops_core::WaitingJobPools>,
) -> ApiResult<Value> {
    use gridops_core::{PoolStanding, WaitingJobOwner};
    let requested_labels = requested.pool_labels.as_slice();
    let rows = sqlx::query(QUEUED_JOB_POOLS)
        .bind(repository_id)
        .bind(repository_id)
        .bind(installation_id)
        .bind(&user.id)
        .fetch_all(&state.database)
        .await?;
    let owner = waiting.and_then(|job| job.owner.as_ref());
    let standing = |pool: &str| {
        waiting.and_then(|job| {
            job.matching
                .iter()
                .position(|(id, _)| id == pool)
                .map(|index| (index, job.matching[index].1))
        })
    };
    let owner_index = owner.and_then(|owner| standing(owner.pool_id()).map(|(index, _)| index));
    let candidates = rows
        .iter()
        .map(|row| {
            let pool_id = row.get::<String, _>("id");
            let pool_name = row.get::<String, _>("name");
            let mut configured_labels = json_array(row.get::<&str, _>("labels"));
            if !configured_labels
                .iter()
                .any(|label| label.eq_ignore_ascii_case(&pool_name))
            {
                configured_labels.push(pool_name.clone());
            }
            let exclusive = row.get::<bool, _>("exclusive_labels");
            let platforms = serde_json::from_str::<Vec<(String, String, String)>>(
                row.get::<&str, _>("platforms"),
            )
            .unwrap_or_default();
            let machines_only = platforms
                .iter()
                .any(|(_, _, placement)| placement == "machines");
            let providers = if machines_only {
                Vec::new()
            } else {
                json_array(row.get::<&str, _>("providers"))
            };
            let matching_provider = compatible_runner_provider(
                &providers,
                requested_labels,
                &configured_labels,
                exclusive,
            )
            .or_else(|| {
                platforms.iter().find_map(|(os, arch, _)| {
                    let platform = (
                        serde_json::from_value(json!(os)).ok()?,
                        serde_json::from_value(json!(arch)).ok()?,
                    );
                    gridops_core::fleet::targets::platform_supports_labels(
                        platform.0,
                        platform.1,
                        requested_labels,
                        &configured_labels,
                        exclusive,
                    )
                    .then(|| format!("machines ({os} {arch})"))
                })
            });
            let active = row.get::<i64, _>("active_runners");
            let maximum = row.get::<i64, _>("max_count");
            let paused = row.get::<bool, _>("paused");
            let status = if paused {
                "paused"
            } else {
                match standing(&pool_id) {
                    None => "incompatible",
                    Some((_, PoolStanding::Paused)) => "paused",
                    Some((_, PoolStanding::Manual)) => "manual",
                    Some((_, PoolStanding::CircuitOpen)) => "circuit_open",
                    Some((index, PoolStanding::Scales)) => match owner {
                        Some(WaitingJobOwner::Scaling(owner)) if owner.over_capacity => {
                            "at_capacity"
                        }
                        Some(WaitingJobOwner::Scaling(owner)) if owner.pool_id == pool_id => {
                            "ready"
                        }
                        // Jobs go to the first pool with room, so a pool ahead
                        // of the owner had none left.
                        _ if owner_index.is_some_and(|owner| index < owner) => "at_capacity",
                        _ => "standby",
                    },
                }
            };
            let available_capacity = maximum.saturating_sub(active);
            json!({
                "id": pool_id, "name": pool_name,
                "status": status, "provider": matching_provider,
                "owner": owner.is_some_and(|owner| owner.pool_id() == pool_id),
                "activeRunners": active, "busyRunners": row.get::<i64, _>("busy_runners"),
                "maximumRunners": maximum, "availableCapacity": available_capacity,
            })
        })
        .collect::<Vec<_>>();
    let shown = owner.and_then(|owner| {
        candidates
            .iter()
            .find(|candidate| candidate["id"] == owner.pool_id())
    });
    let any = |status: &str| {
        candidates
            .iter()
            .any(|candidate| candidate["status"] == status)
    };
    let summary = match (owner, shown) {
        _ if candidates.is_empty() => {
            "No accessible runner pool is assigned to this repository.".to_owned()
        }
        (Some(WaitingJobOwner::Scaling(owner)), Some(_)) if owner.over_capacity => {
            "A matching pool exists, but every compatible pool is currently at its configured limit."
                .to_owned()
        }
        (Some(WaitingJobOwner::Scaling(_)), Some(_)) => {
            "A matching pool has configured headroom; GridOps will attempt capacity admission on its next reconcile."
                .to_owned()
        }
        (Some(WaitingJobOwner::Scaling(_)), None) => {
            "A pool that also covers repositories you can't access will start a runner for this job."
                .to_owned()
        }
        (Some(WaitingJobOwner::Manual { .. }), Some(pool)) if requested.run_label.is_some() => {
            format!(
                "No autoscaling pool can start a runner for this job. {} matches it but is in manual mode: GridOps does not start runners for queued jobs in manual mode, and the pool's own runners can't take a job that asks for a runner of its workflow run. The job will not start until autoscaling is turned on.",
                pool["name"].as_str().unwrap_or_default()
            )
        }
        (Some(WaitingJobOwner::Manual { .. }), Some(pool)) => {
            let name = pool["name"].as_str().unwrap_or_default();
            match pool["activeRunners"].as_i64().unwrap_or_default() {
                0 => format!(
                    "No autoscaling pool can start a runner for this job. {name} matches it but is in manual mode with no runners: GridOps does not start runners for queued jobs in manual mode, so the job will not start until the pool's desired count is raised or autoscaling is turned on."
                ),
                active => format!(
                    "No autoscaling pool can start a runner for this job. {name} matches it but is in manual mode: GridOps does not start runners for queued jobs in manual mode, so the job waits for one of the pool's {active} {} to be free. Turn autoscaling on for GridOps to add runners for it.",
                    if active == 1 { "runner" } else { "runners" }
                ),
            }
        }
        (Some(WaitingJobOwner::Manual { .. }), None) => {
            "No autoscaling pool can start a runner for this job. A manual-mode pool that also covers repositories you can't access matches it, but GridOps does not start runners for queued jobs in manual mode."
                .to_owned()
        }
        (None, _) if any("circuit_open") => {
            "A matching pool needs a provisioning retry before GridOps can start another runner."
                .to_owned()
        }
        (None, _)
            if candidates.iter().any(|candidate| {
                candidate["id"]
                    .as_str()
                    .and_then(standing)
                    .is_some_and(|(_, standing)| standing == PoolStanding::Paused)
            }) =>
        {
            "A pool that matches this job is paused, so GridOps will not start a runner for it."
                .to_owned()
        }
        (None, _) => "No assigned pool matches every requested runner label.".to_owned(),
    };
    Ok(json!({
        "summary": summary,
        "requestedLabels": requested_labels,
        "candidates": candidates,
    }))
}

fn workflow_action_endpoint(action: &str) -> ApiResult<&'static str> {
    match action {
        "cancel" => Ok("cancel"),
        "force-cancel" => Ok("force-cancel"),
        "rerun" => Ok("rerun"),
        "rerun-failed" => Ok("rerun-failed-jobs"),
        _ => Err(ApiError::BadRequest("Workflow action is invalid.".into())),
    }
}

pub(crate) fn empty_paginated_page(page: i64, per_page: i64) -> Json<Value> {
    Json(json!({
        "authenticated": false,
        "items": [],
        "total": 0,
        "page": page,
        "perPage": per_page,
    }))
}

pub(crate) fn paginated_page(items: &[Value], total: i64, page: i64, per_page: i64) -> Json<Value> {
    Json(json!({
        "authenticated": true,
        "items": items,
        "total": total,
        "page": page,
        "perPage": per_page,
    }))
}

pub(crate) fn pagination(page: Option<i64>, per_page: Option<i64>) -> (i64, i64) {
    let page = query_page(page);
    let per_page = per_page.unwrap_or(DEFAULT_PAGE_SIZE).clamp(1, 100);
    (page, per_page)
}

pub(crate) fn bounded_pagination(requested_page: i64, total: i64, per_page: i64) -> (i64, i64) {
    let total_pages = total.saturating_add(per_page - 1) / per_page;
    let page = requested_page.min(total_pages.max(1));
    let offset = page.saturating_sub(1).saturating_mul(per_page);
    (page, offset)
}

fn query_page(page: Option<i64>) -> i64 {
    page.unwrap_or(1).clamp(1, 1_000_000)
}

fn like_pattern(value: &str) -> String {
    let escaped = value
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_");
    format!("%{escaped}%")
}

fn json_array(value: &str) -> Vec<String> {
    serde_json::from_str(value).unwrap_or_default()
}

fn normalized_pool_labels(name: &str, additional: &[String]) -> ApiResult<Vec<String>> {
    let mut labels = additional.to_vec();
    labels.push(name.to_owned());
    labels.sort();
    labels.dedup();
    if labels.len() > 20 {
        return Err(ApiError::BadRequest(
            "A runner pool can have at most 20 labels including its pool-name label.".into(),
        ));
    }
    Ok(labels)
}

fn runner_pool_defaults(image: &str, runner_host: &ManagerCapacity) -> Value {
    let tart_image = default_tart_image();
    json!({
        "provider": "docker", "providers": ["docker"], "image": image,
        "dockerImage": image, "tartImage": tart_image, "macosRuntime": "vm",
        "labels": ["gridops"], "cpuLimit": 2,
        "memoryLimitMb": 2048, "desiredCount": 1, "minCount": 0, "maxCount": 10,
        "autoscalingEnabled": true, "queueScaleFactor": 1, "idleTimeoutMinutes": 5,
        "runnerGroupId": 1, "maxCpuLimit": runner_host.cpu, "maxMemoryLimitMb": runner_host.memory_mb,
        "runnerHost": runner_host.host,
    })
}

pub(crate) fn default_tart_image() -> String {
    std::env::var("GRIDOPS_TART_RUNNER_IMAGE").unwrap_or_else(|_| "gridops-macos-tahoe-base".into())
}

/// What the built-in runner host allows a pool: its safe CPU and memory
/// budget, and which machine that is.
struct ManagerCapacity {
    cpu: i64,
    memory_mb: i64,
    /// Which host the budget is about, for the capacity warning.
    host: Value,
}

async fn manager_resource_capacity(state: &AppState) -> ManagerCapacity {
    // With the built-in host off its budget governs nothing, so none is shown.
    if !builtin_host_enabled(state).await {
        return ManagerCapacity {
            cpu: FALLBACK_MANAGER_CPU_LIMIT,
            memory_mb: FALLBACK_MANAGER_MEMORY_LIMIT_MB,
            host: Value::Null,
        };
    }
    let manager = manager_json(state, Method::GET, "v1/health", None)
        .await
        .ok();
    let cpu = manager
        .as_ref()
        .and_then(|value| {
            value
                .get("capacity")
                .and_then(|capacity| capacity.get("cpuBudget"))
                .and_then(Value::as_f64)
                .map(|cpus| cpus.floor() as i64)
                .filter(|cpus| *cpus > 0)
        })
        .unwrap_or(FALLBACK_MANAGER_CPU_LIMIT)
        .max(1);
    let memory = manager
        .as_ref()
        .and_then(|value| {
            value
                .get("capacity")
                .and_then(|capacity| capacity.get("memoryBudgetMb"))
                .and_then(Value::as_i64)
                .filter(|memory| *memory >= 256)
        })
        .unwrap_or(FALLBACK_MANAGER_MEMORY_LIMIT_MB)
        .max(256);
    let host = manager.as_ref().map_or(Value::Null, |value| {
        json!({
            "name": value.get("hostName").and_then(Value::as_str).filter(|name| !name.is_empty()),
            "cpus": value.get("availableCpus"),
            "memoryMb": value.get("totalMemoryMb"),
        })
    });
    ManagerCapacity {
        cpu,
        memory_mb: memory,
        host,
    }
}

fn capacity_window(window: &str) -> Option<(i64, i64)> {
    match window {
        "24h" => Some((86_400_000, 5 * 60_000)),
        "7d" => Some((7 * 86_400_000, 30 * 60_000)),
        "30d" => Some((30 * 86_400_000, 2 * 60 * 60_000)),
        _ => None,
    }
}

/// How long fleet runners on the viewer's pools took to start since `since`,
/// phase by phase: waiting for room on a machine, preparing it, waiting to be
/// told to start (which happens on a reconciler pass), and starting until the
/// runner took its first job. Each phase counts the runners that got through it.
async fn runner_start_phases(state: &AppState, user_id: &str, since: i64) -> ApiResult<Value> {
    let rows = sqlx::query(
        // A retry may have the turn, and so the time, of the request before it (#409).
        r#"SELECT CASE WHEN i.retry_of_placement_id IS NULL THEN i.created_at ELSE
               (SELECT made.created_at FROM fleet_operations made WHERE made.id=i.id) END AS requested_at,
             pl.created_at AS placed_at,
             (SELECT MIN(c.issued_at) FROM host_commands c
               WHERE c.placement_id=pl.id AND c.kind='prepare_environment') AS prepare_sent_at,
             (SELECT MIN(result.received_at) FROM host_commands c
                JOIN host_command_results result ON result.command_id=c.id
               WHERE c.placement_id=pl.id AND c.kind='prepare_environment' AND c.state='succeeded') AS prepared_at,
             (SELECT MIN(c.issued_at) FROM host_commands c
               WHERE c.placement_id=pl.id AND c.kind='start_runner') AS start_sent_at,
             (SELECT MIN(e.created_at) FROM runner_events e
               WHERE e.runner_id=i.workload_id AND e.event='Workflow job in_progress') AS first_job_at
           FROM workload_placements pl JOIN workload_intents i ON i.id=pl.intent_id
          WHERE pl.created_at>=?
            AND EXISTS (SELECT 1 FROM runner_pool_installations mapped
                  JOIN user_installations access ON access.installation_id=mapped.installation_id
                 WHERE mapped.pool_id=i.pool_id AND access.user_id=?)"#,
    )
    .bind(since)
    .bind(user_id)
    .fetch_all(&state.database)
    .await?;
    let span = |from: &str, to: &str| {
        rows.iter()
            .filter_map(|row| {
                let from = row.get::<Option<i64>, _>(from)?;
                let to = row.get::<Option<i64>, _>(to)?;
                (to >= from).then_some(to - from)
            })
            .collect::<Vec<_>>()
    };
    let summary = |values: Vec<i64>| {
        json!({
            "sampleSize": values.len(),
            "p50Seconds": percentile_millis(&values, 50).map(millis_to_seconds),
            "p95Seconds": percentile_millis(&values, 95).map(millis_to_seconds),
        })
    };
    let phase = |id: &str, from: &str, to: &str| {
        let mut phase = summary(span(from, to));
        phase["id"] = json!(id);
        phase
    };
    Ok(json!({
        "phases": [
            phase("room", "requested_at", "placed_at"),
            phase("preparing", "prepare_sent_at", "prepared_at"),
            phase("waitingToStart", "prepared_at", "start_sent_at"),
            phase("starting", "start_sent_at", "first_job_at"),
        ],
        "total": summary(span("requested_at", "first_job_at")),
    }))
}

/// Days of finished jobs the machine comparison covers.
const MACHINE_WINDOW_DAYS: i64 = 7;
/// Same-job comparisons a machine needs before it can be called the fastest.
const MIN_COMPARED_JOBS: usize = 3;

/// How each fleet machine ran the viewer's jobs since `since`. Speed compares
/// like with like: each successful job against the typical time of the same
/// job (repository, workflow and job name) on every machine that ran it, so a
/// machine doesn't look fast just because it got short jobs.
/// Disk alarms for the server's own volume and every fresh fleet host.
/// Infrastructure-level, so like the fleet pages they are for system
/// admins; a host that stops reporting never raises a disk alarm.
async fn disk_alerts(state: &AppState, role: &str, now: i64) -> Vec<Value> {
    if role != "admin" {
        return Vec::new();
    }
    let level = |alarm: gridops_core::disk::DiskAlarm| match alarm {
        gridops_core::disk::DiskAlarm::Critical => "error",
        gridops_core::disk::DiskAlarm::Warning => "warning",
    };
    let detail = |total: u64, free: u64| {
        format!(
            "{:.1} GiB free of {:.0} GiB ({:.0}% free)",
            gridops_core::disk::gib(free),
            gridops_core::disk::gib(total),
            free as f64 / total as f64 * 100.0
        )
    };
    let mut alerts = Vec::new();
    // The server's own filesystem: the SQLite database, retained logs and
    // the Docker root all share it, and once it fills GridOps stops.
    let database = state.config.database_path();
    let volume = database
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(std::path::Path::new("/"));
    if let Some((total, free)) = gridops_core::disk::filesystem_bytes(volume) {
        if let Some(alarm) = gridops_core::disk::alarm_for(total, free) {
            alerts.push(json!({
                "level": level(alarm),
                "title": "GridOps server disk is running out of space",
                "detail": if builtin_host_enabled(state).await {
                    format!(
                        "{} — the manager also stops admitting runners below its free-disk watermark",
                        detail(total, free)
                    )
                } else {
                    detail(total, free)
                },
                "href": "/settings/runner-host",
            }));
        }
    }
    if let Ok(disks) = fleet_root_disks(&state.database, now).await {
        for disk in disks {
            if let Some(alarm) = gridops_core::disk::alarm_for(disk.total_bytes, disk.free_bytes) {
                let name = disk.host_name;
                alerts.push(json!({
                    "level": level(alarm),
                    "title": format!("Fleet machine {name} is running out of disk"),
                    "detail": detail(disk.total_bytes, disk.free_bytes),
                    "href": "/fleet",
                }));
            }
        }
    }
    alerts
}

/// How recent a fleet machine's heartbeat must be for its disk to alarm.
const DISK_ALARM_HEARTBEAT_MILLIS: i64 = 120_000;

/// A fleet machine's root disk, as its disk alarm reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FleetRootDisk {
    pub(crate) host_id: String,
    pub(crate) host_name: String,
    /// The root domain's observed size (`fleet_observed_domains`), not its
    /// admin-set budget.
    pub(crate) total_bytes: u64,
    /// The newest sample's free space.
    pub(crate) free_bytes: u64,
}

/// The root disk of every approved, unretired fleet machine with a heartbeat
/// in the last 120 s: the newest sample's free space against the root
/// domain's observed size. The one read behind both disk alarms, the
/// Overview's and fleet health's (#240), so they always agree; each machine's
/// alarm is `disk::alarm_for(total_bytes, free_bytes)`. A machine with no
/// observed size or no sample with free space is left out.
pub(crate) async fn fleet_root_disks(
    database: &sqlx::SqlitePool,
    now: i64,
) -> sqlx::Result<Vec<FleetRootDisk>> {
    let rows = sqlx::query(concat!(
        r#"SELECT fh.id AS host_id,fh.name AS host_name,
                  (SELECT s.disk_free_bytes FROM host_samples s
                    WHERE s.host_id=fh.id AND s.disk_free_bytes IS NOT NULL
                    ORDER BY s.observed_at DESC LIMIT 1) AS free_bytes,
                  d.disk_bytes AS total_bytes
             FROM fleet_hosts fh
             JOIN fleet_observed_domains d
               ON d.host_id=fh.id AND d.local_key='root'
            WHERE "#,
        // The fleet machines (#262), as the fleet health page reads them.
        gridops_core::fleet_machine_now!("fh"),
        " AND fh.last_heartbeat_at>=?"
    ))
    .bind(now - DISK_ALARM_HEARTBEAT_MILLIS)
    .fetch_all(database)
    .await?;
    Ok(rows
        .into_iter()
        .filter_map(|row| {
            let free = u64::try_from(row.get::<Option<i64>, _>("free_bytes")?).ok()?;
            let total = u64::try_from(row.get::<Option<i64>, _>("total_bytes")?).ok()?;
            Some(FleetRootDisk {
                host_id: row.get("host_id"),
                host_name: row.get("host_name"),
                total_bytes: total,
                free_bytes: free,
            })
        })
        .collect())
}

/// One alert per machine set aside from new placements because it keeps
/// failing runner starts (see `gridops_core::fleet::start_health`). Machines
/// are infrastructure, so like the disk alarms these are for system admins.
/// The gate is the one admission and the machine read use; the alert goes
/// once it lifts. `until` is when the machine is reconsidered if nothing else
/// changes, for the page to show in the reader's time.
async fn start_gate_alerts(state: &AppState, role: &str, now: i64) -> Vec<Value> {
    use gridops_core::fleet::{failure::PLACEMENT_FAILED_EVENT, start_health};
    if role != "admin" {
        return Vec::new();
    }
    let alerts = async {
        let mut tx = state.database.begin().await?;
        // Only a machine with a failure in the window can be gated, so the
        // gate is asked of those alone.
        let hosts: Vec<(String, String)> = sqlx::query_as(
            r#"SELECT fh.id,fh.name FROM fleet_hosts fh
                WHERE fh.deleted_at IS NULL
                  AND fh.enrollment_state='approved'
                  AND fh.lifecycle_state NOT IN ('retired')
                  AND EXISTS (SELECT 1 FROM fleet_events e
                    WHERE e.host_id=fh.id AND e.kind=? AND e.created_at>=?)
                ORDER BY fh.name,fh.id"#,
        )
        .bind(PLACEMENT_FAILED_EVENT)
        .bind(now - start_health::START_GATE_WINDOW_MILLIS)
        .fetch_all(&mut *tx)
        .await?;
        let mut alerts = Vec::new();
        for (id, name) in hosts {
            if let Some(gate) = start_health::start_gate(&mut tx, &id, now).await? {
                alerts.push(json!({
                    "level": "warning",
                    "title": format!("Fleet machine {name} is not accepting new runners"),
                    "detail": gate.message(),
                    "until": iso(gate.until),
                    "href": format!("/fleet/machines/{id}"),
                }));
            }
        }
        Ok::<_, sqlx::Error>(alerts)
    };
    alerts.await.unwrap_or_else(|error| {
        tracing::warn!(%error, "could not read machines set aside for failing starts");
        Vec::new()
    })
}

async fn machine_performance(state: &AppState, user_id: &str, since: i64) -> ApiResult<Value> {
    #[derive(Default)]
    struct Machine {
        id: String,
        name: String,
        os: String,
        architecture: String,
        jobs: i64,
        succeeded: i64,
        failed: i64,
        durations: Vec<i64>,
        /// Each compared job's time as a percentage of that job's typical time.
        percents: Vec<i64>,
    }
    let rows = sqlx::query(
        r#"SELECT fh.id AS host_id,fh.name AS host_name,fh.host_os,fh.architecture,
             wr.repository_id,wr.workflow_name,wj.name AS job_name,wj.conclusion,
             wj.started_at,wj.completed_at
           FROM workflow_jobs wj
           JOIN workflow_runs wr ON wr.id=wj.run_id
           JOIN repositories repo ON repo.id=wr.repository_id
           JOIN user_installations ui ON ui.installation_id=repo.installation_id AND ui.user_id=?
           JOIN runners r ON r.id=(SELECT named.id FROM runners named WHERE named.name=wj.runner_name
             ORDER BY named.created_at DESC LIMIT 1)
           JOIN workload_placements wp ON wp.id=(SELECT latest.id FROM workload_placements latest
             WHERE latest.workload_id=r.id ORDER BY latest.generation DESC LIMIT 1)
           JOIN fleet_hosts fh ON fh.id=wp.host_id AND fh.deleted_at IS NULL
          WHERE wj.status='completed' AND wj.completed_at>=? AND wj.started_at IS NOT NULL
            AND COALESCE(wj.runner_name,'')<>''"#,
    )
    .bind(user_id)
    .bind(since)
    .fetch_all(&state.database)
    .await?;
    let mut machines = Vec::<Machine>::new();
    let mut slots = HashMap::<String, usize>::new();
    let mut same_job = HashMap::<(i64, String, String), Vec<(usize, i64)>>::new();
    for row in &rows {
        let id = row.get::<String, _>("host_id");
        let slot = *slots.entry(id.clone()).or_insert_with(|| {
            machines.push(Machine {
                id,
                name: row.get("host_name"),
                os: row.get("host_os"),
                architecture: row.get("architecture"),
                ..Machine::default()
            });
            machines.len() - 1
        });
        let machine = &mut machines[slot];
        machine.jobs += 1;
        match row.get::<Option<String>, _>("conclusion").as_deref() {
            Some("success") => {
                machine.succeeded += 1;
                let millis = row.get::<i64, _>("completed_at") - row.get::<i64, _>("started_at");
                if millis > 0 {
                    machine.durations.push(millis);
                    same_job
                        .entry((
                            row.get("repository_id"),
                            row.get("workflow_name"),
                            row.get("job_name"),
                        ))
                        .or_default()
                        .push((slot, millis));
                }
            }
            Some("failure") => machine.failed += 1,
            _ => {}
        }
    }
    for runs in same_job.values() {
        let ran_on = runs.iter().map(|(slot, _)| *slot).collect::<HashSet<_>>();
        let durations = runs.iter().map(|(_, millis)| *millis).collect::<Vec<_>>();
        let Some(typical) = percentile_millis(&durations, 50).filter(|_| ran_on.len() > 1) else {
            continue;
        };
        for (slot, millis) in runs {
            machines[*slot].percents.push(millis * 100 / typical.max(1));
        }
    }
    let relative = |machine: &Machine| {
        (machine.percents.len() >= MIN_COMPARED_JOBS)
            .then(|| percentile_millis(&machine.percents, 50))
            .flatten()
    };
    let ranked = machines
        .iter()
        .filter_map(|machine| Some((relative(machine)?, &machine.id)))
        .collect::<Vec<_>>();
    let fastest = (ranked.len() > 1)
        .then(|| ranked.iter().min().map(|(_, id)| (*id).clone()))
        .flatten();
    machines.sort_by(|left, right| {
        right
            .jobs
            .cmp(&left.jobs)
            .then_with(|| left.name.cmp(&right.name))
    });
    let items = machines
        .iter()
        .map(|machine| {
            json!({
                "id": machine.id, "name": machine.name, "os": machine.os,
                "architecture": machine.architecture, "jobs": machine.jobs,
                "succeeded": machine.succeeded, "failed": machine.failed,
                "medianSeconds": percentile_millis(&machine.durations, 50).map(millis_to_seconds),
                "relativePercent": relative(machine), "comparedJobs": machine.percents.len(),
                "fastest": fastest.as_ref() == Some(&machine.id),
            })
        })
        .collect::<Vec<_>>();
    Ok(json!({ "windowDays": MACHINE_WINDOW_DAYS, "items": items }))
}

/// How long reconciler passes took since `since`, and how often they're meant
/// to run.
async fn reconciler_passes(state: &AppState, since: i64) -> ApiResult<Value> {
    let durations: Vec<i64> =
        sqlx::query_scalar("SELECT duration_ms FROM reconciler_passes WHERE started_at>=?")
            .bind(since)
            .fetch_all(&state.database)
            .await?;
    Ok(json!({
        "sampleSize": durations.len(),
        "p50Seconds": percentile_millis(&durations, 50).map(millis_to_seconds),
        "p95Seconds": percentile_millis(&durations, 95).map(millis_to_seconds),
        "intervalSeconds": setting_i64_value(state, "reconcileIntervalSeconds", 30).await,
    }))
}

fn percentile_millis(values: &[i64], percentile: usize) -> Option<i64> {
    let mut values = values.to_vec();
    values.sort_unstable();
    let index = values
        .len()
        .saturating_mul(percentile.clamp(1, 100))
        .saturating_add(99)
        / 100;
    let index = index.checked_sub(1)?;
    values.get(index).copied()
}

fn millis_to_seconds(value: i64) -> i64 {
    value.saturating_add(999) / 1_000
}

fn format_duration_millis(value: i64) -> String {
    let seconds = millis_to_seconds(value);
    if seconds >= 3_600 {
        format!("{}h {}m", seconds / 3_600, (seconds % 3_600) / 60)
    } else if seconds >= 60 {
        format!("{}m {}s", seconds / 60, seconds % 60)
    } else {
        format!("{seconds}s")
    }
}

fn iso(value: i64) -> String {
    iso_optional(Some(value)).unwrap_or_default()
}

fn iso_optional(value: Option<i64>) -> Option<String> {
    value
        .and_then(chrono::DateTime::from_timestamp_millis)
        .map(|date| date.to_rfc3339_opts(SecondsFormat::Millis, true))
}

fn active_status(status: &str) -> bool {
    matches!(
        status,
        "starting" | "online" | "idle" | "busy" | "paused" | "stopped"
    )
}

fn stored_i64(values: &HashMap<String, Value>, key: &str, fallback: i64) -> i64 {
    values.get(key).and_then(Value::as_i64).unwrap_or(fallback)
}

async fn builtin_host_enabled(state: &AppState) -> bool {
    gridops_core::builtin_host::is_enabled(&state.database).await
}

/// What a request that would start a runner on the built-in host is told
/// while the host is off.
fn builtin_host_refusal() -> ApiError {
    ApiError::Refused {
        code: gridops_core::builtin_host::DISABLED_CODE,
        message: gridops_core::builtin_host::DISABLED_MESSAGE.into(),
    }
}

/// Why a pool cannot run, or `null`: shown instead of leaving it stuck.
fn cannot_run(blocked: bool) -> Value {
    if blocked {
        json!({
            "code": gridops_core::builtin_host::DISABLED_CODE,
            "message": gridops_core::builtin_host::POOL_REASON,
        })
    } else {
        Value::Null
    }
}

async fn setting_bool(state: &AppState, key: &str, fallback: bool) -> bool {
    sqlx::query_scalar::<_, String>("SELECT value FROM settings WHERE key=?")
        .bind(key)
        .fetch_optional(&state.database)
        .await
        .ok()
        .flatten()
        .and_then(|value| serde_json::from_str::<bool>(&value).ok())
        .unwrap_or(fallback)
}

async fn setting_i64_value(state: &AppState, key: &str, fallback: i64) -> i64 {
    sqlx::query_scalar::<_, String>("SELECT value FROM settings WHERE key=?")
        .bind(key)
        .fetch_optional(&state.database)
        .await
        .ok()
        .flatten()
        .and_then(|value| serde_json::from_str::<i64>(&value).ok())
        .unwrap_or(fallback)
}

fn runner_registration_url(account_login: &str, repository: Option<&RepositoryCapacity>) -> String {
    match repository {
        Some(repository) => format!(
            "https://github.com/{}/{}",
            repository.owner, repository.name
        ),
        None => format!("https://github.com/{account_login}"),
    }
}

fn github_installation_settings_url(account_type: &str, account_login: &str, id: i64) -> String {
    if account_type == "Organization" {
        format!("https://github.com/organizations/{account_login}/settings/installations/{id}")
    } else {
        format!("https://github.com/settings/installations/{id}")
    }
}

fn structured_step_json(step: &StructuredLogStep) -> Value {
    json!({
        "number": step.number,
        "name": step.name,
        "status": step.status,
        "conclusion": step.conclusion,
        "startedAt": step.started_at,
        "completedAt": step.completed_at,
        "lines": step.lines.iter().map(|line| json!({
            "timestamp": line.timestamp,
            "text": line.text,
            "level": line.level,
        })).collect::<Vec<_>>(),
    })
}

fn log_annotation_json(annotation: &LogAnnotation) -> Value {
    json!({
        "level": annotation.level,
        "message": annotation.message,
        "stepNumber": annotation.step_number,
        "stepName": annotation.step_name,
    })
}

#[allow(dead_code)]
fn backup_path(database: &PathBuf, name: &str) -> PathBuf {
    database.with_file_name(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capacity_windows_have_bounded_chart_resolution() {
        assert_eq!(capacity_window("24h"), Some((86_400_000, 300_000)));
        assert_eq!(capacity_window("7d"), Some((604_800_000, 1_800_000)));
        assert_eq!(capacity_window("30d"), Some((2_592_000_000, 7_200_000)));
        assert_eq!(capacity_window("1y"), None);
    }

    #[test]
    fn slo_percentiles_use_sorted_observations_and_seconds_round_up() {
        let values = [9_900, 100, 4_000, 2_001];
        assert_eq!(percentile_millis(&values, 50), Some(2_001));
        assert_eq!(percentile_millis(&values, 95), Some(9_900));
        assert_eq!(percentile_millis(&[], 95), None);
        assert_eq!(millis_to_seconds(2_001), 3);
        assert_eq!(format_duration_millis(61_001), "1m 2s");
    }

    #[test]
    fn pool_labels_include_name_and_enforce_total_limit() {
        assert_eq!(
            normalized_pool_labels("linux", &["docker".into(), "docker".into()]).ok(),
            Some(vec!["docker".into(), "linux".into()])
        );
        let too_many = (0..20)
            .map(|index| format!("label-{index}"))
            .collect::<Vec<_>>();
        assert!(normalized_pool_labels("linux", &too_many).is_err());
    }

    #[test]
    fn new_runner_pools_start_with_one_runner_but_can_scale_to_zero() {
        let defaults = runner_pool_defaults(
            "runner:latest",
            &ManagerCapacity {
                cpu: 64,
                memory_mb: 262_144,
                host: json!({"name": "docker-host", "cpus": 68, "memoryMb": 276_480}),
            },
        );

        assert_eq!(defaults["desiredCount"], 1);
        assert_eq!(defaults["minCount"], 0);
        // The capacity warning names the host its limits come from.
        assert_eq!(defaults["runnerHost"]["name"], "docker-host");
        assert_eq!(defaults["maxCpuLimit"], 64);
    }

    #[test]
    fn workflow_actions_include_force_cancellation() {
        assert_eq!(workflow_action_endpoint("cancel").ok(), Some("cancel"));
        assert_eq!(
            workflow_action_endpoint("force-cancel").ok(),
            Some("force-cancel")
        );
        assert_eq!(workflow_action_endpoint("rerun").ok(), Some("rerun"));
        assert_eq!(
            workflow_action_endpoint("rerun-failed").ok(),
            Some("rerun-failed-jobs")
        );
        assert!(workflow_action_endpoint("delete").is_err());
    }

    #[test]
    fn repository_search_escapes_like_wildcards() {
        assert_eq!(like_pattern(r"a%b_c\d"), r"%a\%b\_c\\d%");
    }

    #[test]
    fn repository_pages_are_one_based_and_bounded() {
        assert_eq!(query_page(None), 1);
        assert_eq!(query_page(Some(-4)), 1);
        assert_eq!(query_page(Some(7)), 7);
        assert_eq!(query_page(Some(i64::MAX)), 1_000_000);
    }

    #[test]
    fn collection_pagination_is_bounded_and_uses_stable_offsets() {
        assert_eq!(pagination(None, None), (1, DEFAULT_PAGE_SIZE));
        assert_eq!(pagination(Some(3), Some(10)), (3, 10));
        assert_eq!(pagination(Some(-1), Some(500)), (1, 100));
        assert_eq!(bounded_pagination(9, 42, 10), (5, 40));
        assert_eq!(bounded_pagination(3, 0, 25), (1, 0));
    }

    #[test]
    fn settings_report_the_effective_webhook_url() -> anyhow::Result<()> {
        let base_url = url::Url::parse("https://private.example.com")?;
        let public_webhook = url::Url::parse("https://hooks.example.com/api/webhooks/github")?;

        assert_eq!(
            effective_webhook_url(&base_url, None),
            "https://private.example.com/api/webhooks/github"
        );
        assert_eq!(
            effective_webhook_url(&base_url, Some(&public_webhook)),
            "https://hooks.example.com/api/webhooks/github"
        );
        Ok(())
    }

    #[test]
    fn github_installation_settings_urls_follow_account_ownership() {
        assert_eq!(
            github_installation_settings_url("User", "octocat", 12),
            "https://github.com/settings/installations/12"
        );
        assert_eq!(
            github_installation_settings_url("Organization", "octo-org", 34),
            "https://github.com/organizations/octo-org/settings/installations/34"
        );
    }
}
