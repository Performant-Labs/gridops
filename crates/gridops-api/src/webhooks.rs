use axum::{
    Json,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};
use hmac::{Hmac, Mac as _};
use serde_json::{Map, Value, json};
use sha2::Sha256;
use sqlx::{FromRow as _, Row as _, SqlitePool};

use crate::{
    auth::{AuthUser, assert_installation_admin, assert_same_origin, audit, require_system_admin},
    error::{ApiError, ApiResult},
    oauth::sign_out_revoked_user,
    state::AppState,
};
use gridops_core::{
    associate_runner_with_job, compatible_runner_provider, finish_earlier_attempts,
    fleet_health::classifier_cache::{JobOrigin, NewJob, category_for_insert},
    now_millis, plain_queued_jobs, provider_capacities, provider_capacity_deficit,
    record_job_report, scale_up_target,
};

mod gitlab;
mod sweep;
pub use self::gitlab::receive_gitlab;
pub(crate) use self::sweep::{SWEEP_GRACE_MILLIS, WebhookQueue};

const MAX_WEBHOOK_BYTES: usize = 25 * 1024 * 1024;

/// A delivery about to be recorded in `webhook_deliveries`, by `receive` or
/// the GitLab receiver.
struct NewDelivery<'a> {
    id: &'a str,
    event: &'a str,
    action: Option<&'a str>,
    hook_id: Option<i64>,
    installation_id: Option<i64>,
    repository_id: Option<i64>,
    signature_valid: bool,
    payload: &'a Value,
    received_at: i64,
}

/// Records `delivery` as `received`. Answers `false`, writing nothing, when
/// its id is already recorded: that delivery is a duplicate, whatever its
/// status.
async fn record_delivery(database: &SqlitePool, delivery: &NewDelivery<'_>) -> ApiResult<bool> {
    let result = sqlx::query(
        r#"INSERT INTO webhook_deliveries (
          id,event,action,hook_id,installation_id,repository_id,signature_valid,status,payload,received_at
        ) VALUES (?,?,?,?,?,?,?,'received',?,?) ON CONFLICT(id) DO NOTHING"#,
    )
    .bind(delivery.id)
    .bind(delivery.event)
    .bind(delivery.action)
    .bind(delivery.hook_id)
    .bind(delivery.installation_id)
    .bind(delivery.repository_id)
    .bind(delivery.signature_valid)
    .bind(delivery.payload.to_string())
    .bind(delivery.received_at)
    .execute(database)
    .await?;
    Ok(result.rows_affected() != 0)
}

/// Marks a delivery that failed authentication `rejected`.
async fn reject_delivery(database: &SqlitePool, delivery_id: &str, error: &str) -> ApiResult<()> {
    sqlx::query("UPDATE webhook_deliveries SET status='rejected',error=? WHERE id=?")
        .bind(error)
        .bind(delivery_id)
        .execute(database)
        .await?;
    Ok(())
}

/// Marks a delivery `processed`, clearing the error and next attempt a
/// failed one had. Every path that processes a delivery marks it here.
async fn mark_delivery_processed(database: &SqlitePool, delivery_id: &str) -> ApiResult<()> {
    sqlx::query(
        "UPDATE webhook_deliveries SET status='processed',error=NULL,next_attempt_at=NULL,processed_at=?
         WHERE id=?",
    )
    .bind(now_millis())
    .bind(delivery_id)
    .execute(database)
    .await?;
    Ok(())
}

/// The first retry of a failed delivery waits this long; each later one
/// waits twice the one before, up to [`RETRY_BACKOFF_CAP_MS`] (the shape of
/// the reconciler's GitHub runner cleanup).
const RETRY_BACKOFF_BASE_MS: i64 = 30_000;
/// The longest wait between two attempts.
const RETRY_BACKOFF_CAP_MS: i64 = 3_600_000;
/// Doublings past which the wait is at its cap (30 s * 2^7 > 1 h); it also
/// keeps the shift in range.
const RETRY_BACKOFF_MAX_DOUBLINGS: i64 = 7;

/// Marks a delivery `failed` with `error`, cut to 2,000 characters, and
/// counts the attempt (#342): `attempts` goes up by one, and the sweep may
/// retry it once `next_attempt_at` has passed, 30 s after the first failure,
/// doubling to at most an hour. Answers the attempts now recorded. Every path
/// that processes a delivery marks a failure here: the background processor,
/// the sweep, `retry` and the GitLab receiver.
async fn mark_delivery_failed(
    database: &SqlitePool,
    delivery_id: &str,
    error: &ApiError,
) -> ApiResult<i64> {
    let message = error.to_string().chars().take(2_000).collect::<String>();
    let now = now_millis();
    // The right-hand sides read the row's attempts before this update, so
    // the wait after attempt n is 30 s * 2^(n-1), capped.
    let attempts = sqlx::query_scalar::<_, i64>(
        "UPDATE webhook_deliveries SET status='failed',error=?,processed_at=?,
           attempts=attempts+1,
           next_attempt_at=?+min(? << min(max(attempts,0),?),?)
         WHERE id=? RETURNING attempts",
    )
    .bind(&message)
    .bind(now)
    .bind(now)
    .bind(RETRY_BACKOFF_BASE_MS)
    .bind(RETRY_BACKOFF_MAX_DOUBLINGS)
    .bind(RETRY_BACKOFF_CAP_MS)
    .bind(delivery_id)
    .fetch_optional(database)
    .await?;
    Ok(attempts.unwrap_or_default())
}

/// A recorded delivery, read back to be processed again by `retry`, the
/// background processor or the sweep.
#[derive(sqlx::FromRow)]
struct StoredDelivery {
    id: String,
    event: String,
    action: Option<String>,
    signature_valid: bool,
    payload: Option<String>,
}

/// What processing a stored delivery came to; it is marked either way.
enum Processed {
    Processed,
    /// Processing failed with `error`; the delivery now has `attempts`.
    Failed {
        error: ApiError,
        attempts: i64,
    },
}

/// Processes a stored delivery again and marks it `processed` or `failed`.
/// A GitLab delivery is processed by the GitLab path, on the connection its
/// id records; it never reaches GitHub's `process`. Every path that processes
/// a recorded delivery after its request comes through here: `retry`, the
/// background processor and the sweep (A ruling 1).
///
/// # Errors
///
/// `BadRequest`, marking nothing, when the delivery is unsigned or its
/// payload is gone or not a JSON object; a database error when marking it
/// fails.
async fn process_stored(state: &AppState, delivery: &StoredDelivery) -> ApiResult<Processed> {
    if !delivery.signature_valid {
        return Err(ApiError::BadRequest(
            "Only verified webhook payloads can be retried.".into(),
        ));
    }
    let payload = delivery
        .payload
        .as_deref()
        .ok_or_else(|| ApiError::BadRequest("Webhook payload is unavailable.".into()))?;
    let value: Value = serde_json::from_str(payload)
        .map_err(|_| ApiError::BadRequest("Stored webhook payload is invalid.".into()))?;
    let object = value
        .as_object()
        .ok_or_else(|| ApiError::BadRequest("Stored webhook payload is invalid.".into()))?;

    let processed = match gitlab::recorded_connection(&delivery.id) {
        Some(connection_id) => gitlab::reprocess(state, &delivery.id, connection_id, object).await,
        None => process(state, delivery, object).await,
    };
    match processed {
        Ok(()) => {
            mark_delivery_processed(&state.database, &delivery.id).await?;
            Ok(Processed::Processed)
        }
        Err(error) => {
            let attempts = mark_delivery_failed(&state.database, &delivery.id, &error).await?;
            Ok(Processed::Failed { error, attempts })
        }
    }
}

pub async fn receive(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult<(StatusCode, Json<Value>)> {
    if body.len() > MAX_WEBHOOK_BYTES {
        return Err(ApiError::PayloadTooLarge(
            "Webhook payload exceeds 25 MB.".into(),
        ));
    }
    let delivery_id = required_header(&headers, "x-github-delivery")?;
    let event = required_header(&headers, "x-github-event")?;
    let signature = headers
        .get("x-hub-signature-256")
        .and_then(|value| value.to_str().ok());
    let signature_valid = verify_signature(&state, &body, signature).await?;
    let payload: Value = serde_json::from_slice(&body)
        .map_err(|_| ApiError::BadRequest("Webhook payload is not valid JSON.".into()))?;
    let object = payload
        .as_object()
        .ok_or_else(|| ApiError::BadRequest("Webhook payload must be a JSON object.".into()))?;
    let action = string(object, "action");
    let installation_id = nested_i64(object, "installation", "id");
    let repository_id = nested_i64(object, "repository", "id");
    let hook_id = nested_i64(object, "hook", "id");
    let now = now_millis();

    let recorded = record_delivery(
        &state.database,
        &NewDelivery {
            id: &delivery_id,
            event: &event,
            action,
            hook_id,
            installation_id,
            repository_id,
            signature_valid,
            payload: &payload,
            received_at: now,
        },
    )
    .await?;
    if !recorded {
        return Ok((
            StatusCode::ACCEPTED,
            Json(json!({ "accepted": true, "duplicate": true })),
        ));
    }
    if !signature_valid {
        reject_delivery(
            &state.database,
            &delivery_id,
            "Invalid or unavailable webhook signature.",
        )
        .await?;
        return Err(ApiError::Unauthorized);
    }

    // #342: acknowledge first. The background processor takes the delivery
    // from here; one it cannot take now stays `received` for the sweep.
    state.webhook_queue.offer(delivery_id);
    Ok((StatusCode::ACCEPTED, Json(json!({ "accepted": true }))))
}

pub async fn retry(
    State(state): State<AppState>,
    Path(delivery_id): Path<String>,
    headers: HeaderMap,
    user: AuthUser,
) -> ApiResult<Json<Value>> {
    assert_same_origin(&state, &headers)?;
    let row = sqlx::query(
        r#"SELECT id,event,action,installation_id,signature_valid,payload FROM webhook_deliveries wd
           WHERE wd.id=? AND (wd.installation_id IS NULL OR EXISTS (
             SELECT 1 FROM user_installations ui
             WHERE ui.installation_id=wd.installation_id AND ui.user_id=?
           ))"#,
    )
    .bind(&delivery_id)
    .bind(&user.id)
    .fetch_optional(&state.database)
    .await?
    .ok_or_else(|| {
        ApiError::NotFound("Webhook delivery does not exist or is not accessible.".into())
    })?;
    let delivery = StoredDelivery::from_row(&row)?;
    if !delivery.signature_valid {
        return Err(ApiError::BadRequest(
            "Only verified webhook payloads can be retried.".into(),
        ));
    }
    match row.try_get::<Option<i64>, _>("installation_id")? {
        Some(installation_id) => assert_installation_admin(&state, &user, installation_id).await?,
        None => require_system_admin(&user)?,
    }
    // A manual retry counts as an attempt when it fails, like any other.
    if let Processed::Failed { error, .. } = process_stored(&state, &delivery).await? {
        return Err(error);
    }
    audit(
        &state,
        &user,
        "webhook.retried",
        "webhook_delivery",
        Some(&delivery_id),
        json!({}),
    )
    .await?;
    Ok(Json(json!({ "ok": true })))
}

/// Bulk-clears the "N webhook deliveries failed" alert without pretending anything was
/// reprocessed: a batch of failures from an already-fixed bug (or one GitHub's own retries
/// already resolved) otherwise sits in the 24h window forever, since nothing ever marks it
/// as seen. This moves those rows out of `status='failed'` so the dashboard's failure count
/// (which only counts that status) drops, while keeping the rows themselves for history —
/// the delivery list on /webhooks still shows them, just as "Dismissed" instead of "Failed".
pub async fn dismiss_failed(
    State(state): State<AppState>,
    headers: HeaderMap,
    user: AuthUser,
) -> ApiResult<Json<Value>> {
    assert_same_origin(&state, &headers)?;
    let installation_ids = sqlx::query_scalar::<_, Option<i64>>(
        r#"SELECT DISTINCT wd.installation_id FROM webhook_deliveries wd
           WHERE wd.status='failed' AND (wd.installation_id IS NULL OR EXISTS (
             SELECT 1 FROM user_installations ui
             WHERE ui.installation_id=wd.installation_id AND ui.user_id=?
           ))"#,
    )
    .bind(&user.id)
    .fetch_all(&state.database)
    .await?;
    let mut needs_system_admin = false;
    for installation_id in &installation_ids {
        match installation_id {
            Some(id) => assert_installation_admin(&state, &user, *id).await?,
            None => needs_system_admin = true,
        }
    }
    if needs_system_admin {
        require_system_admin(&user)?;
    }
    let dismissed = sqlx::query(
        r#"UPDATE webhook_deliveries SET status='dismissed',processed_at=?
           WHERE status='failed' AND (installation_id IS NULL OR EXISTS (
             SELECT 1 FROM user_installations ui
             WHERE ui.installation_id=webhook_deliveries.installation_id AND ui.user_id=?
           ))"#,
    )
    .bind(now_millis())
    .bind(&user.id)
    .execute(&state.database)
    .await?
    .rows_affected();
    audit(
        &state,
        &user,
        "webhook.dismissed_failed",
        "webhook_delivery",
        None,
        json!({ "count": dismissed }),
    )
    .await?;
    Ok(Json(json!({ "ok": true, "dismissed": dismissed })))
}

async fn process(
    state: &AppState,
    delivery: &StoredDelivery,
    payload: &Map<String, Value>,
) -> ApiResult<()> {
    let action = delivery.action.as_deref();
    match delivery.event.as_str() {
        "ping" => Ok(()),
        "installation" => process_installation(state, action, payload).await,
        "installation_repositories" => process_installation_repositories(state, payload).await,
        "workflow_run" => process_workflow_run(state, payload).await,
        "workflow_job" => process_workflow_job(&state.database, action, payload).await,
        "github_app_authorization" if action == Some("revoked") => {
            if let Some(sender_id) = nested_i64(payload, "sender", "id") {
                let received_at = sqlx::query_scalar::<_, i64>(
                    "SELECT received_at FROM webhook_deliveries WHERE id=?",
                )
                .bind(&delivery.id)
                .fetch_one(&state.database)
                .await?;
                sign_out_revoked_user(&state.database, sender_id, received_at).await?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

async fn process_installation(
    state: &AppState,
    action: Option<&str>,
    payload: &Map<String, Value>,
) -> ApiResult<()> {
    let Some(installation) = nested_object(payload, "installation") else {
        return Ok(());
    };
    let Some(id) = i64_value(installation, "id") else {
        return Ok(());
    };
    if action == Some("deleted") {
        let now = now_millis();
        sqlx::query("UPDATE installations SET suspended_at=COALESCE(suspended_at,?),updated_at=? WHERE id=?")
            .bind(now)
            .bind(now)
            .bind(id)
            .execute(&state.database)
            .await?;
        sqlx::query(
            r#"UPDATE runner_pools SET paused=1,state='draining',updated_at=?
              WHERE state!='deleting' AND EXISTS (SELECT 1 FROM runner_pool_installations mapped
                WHERE mapped.pool_id=runner_pools.id AND mapped.installation_id=?)"#,
        )
        .bind(now)
        .bind(id)
        .execute(&state.database)
        .await?;
        return Ok(());
    }
    let Some(account) = nested_object(installation, "account") else {
        return Ok(());
    };
    let now = now_millis();
    sqlx::query(
        r#"INSERT INTO installations (
          id,account_id,account_login,account_type,account_avatar_url,target_type,
          repository_selection,permissions,events,suspended_at,last_synced_at,created_at,updated_at
        ) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?)
        ON CONFLICT(id) DO UPDATE SET account_login=excluded.account_login,
          account_type=excluded.account_type,account_avatar_url=excluded.account_avatar_url,
          repository_selection=excluded.repository_selection,permissions=excluded.permissions,
          events=excluded.events,suspended_at=excluded.suspended_at,
          last_synced_at=excluded.last_synced_at,updated_at=excluded.updated_at"#,
    )
    .bind(id)
    .bind(i64_value(account, "id").unwrap_or_default())
    .bind(string(account, "login").unwrap_or("unknown"))
    .bind(string(account, "type").unwrap_or("User"))
    .bind(string(account, "avatar_url"))
    .bind(string(installation, "target_type").unwrap_or("User"))
    .bind(string(installation, "repository_selection").unwrap_or("selected"))
    .bind(
        installation
            .get("permissions")
            .unwrap_or(&Value::Null)
            .to_string(),
    )
    .bind(
        installation
            .get("events")
            .unwrap_or(&Value::Null)
            .to_string(),
    )
    .bind(date_value(installation, "suspended_at"))
    .bind(now)
    .bind(now)
    .bind(now)
    .execute(&state.database)
    .await?;
    if date_value(installation, "suspended_at").is_some() {
        sqlx::query(
            r#"UPDATE runner_pools SET paused=1,state='draining',updated_at=?
              WHERE state!='deleting' AND EXISTS (SELECT 1 FROM runner_pool_installations mapped
                WHERE mapped.pool_id=runner_pools.id AND mapped.installation_id=?)"#,
        )
        .bind(now)
        .bind(id)
        .execute(&state.database)
        .await?;
    }
    Ok(())
}

async fn process_installation_repositories(
    state: &AppState,
    payload: &Map<String, Value>,
) -> ApiResult<()> {
    let Some(installation_id) = nested_i64(payload, "installation", "id") else {
        return Ok(());
    };
    let now = now_millis();
    for value in array(payload, "repositories_added") {
        let Some(repository) = value.as_object() else {
            continue;
        };
        let (Some(id), Some(full_name)) =
            (i64_value(repository, "id"), string(repository, "full_name"))
        else {
            continue;
        };
        let (owner, name) = full_name.split_once('/').unwrap_or(("unknown", full_name));
        sqlx::query(
            r#"INSERT INTO repositories (
              id,installation_id,owner,name,full_name,private,archived,default_branch,
              html_url,last_synced_at,created_at,updated_at
            ) VALUES (?,?,?,?,?,?,?,?,?,?,?,?)
            ON CONFLICT(id) DO UPDATE SET installation_id=excluded.installation_id,
              owner=excluded.owner,name=excluded.name,full_name=excluded.full_name,
              private=excluded.private,archived=0,default_branch=excluded.default_branch,
              html_url=excluded.html_url,
              last_synced_at=excluded.last_synced_at,updated_at=excluded.updated_at"#,
        )
        .bind(id)
        .bind(installation_id)
        .bind(owner)
        .bind(name)
        .bind(full_name)
        .bind(bool_value(repository, "private"))
        .bind(false)
        .bind(string(repository, "default_branch").unwrap_or("master"))
        .bind(
            string(repository, "html_url")
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| format!("https://github.com/{full_name}")),
        )
        .bind(now)
        .bind(now)
        .bind(now)
        .execute(&state.database)
        .await?;
    }
    for value in array(payload, "repositories_removed") {
        if let Some(id) = value.as_object().and_then(|object| i64_value(object, "id")) {
            sqlx::query("UPDATE repositories SET archived=1,updated_at=? WHERE id=?")
                .bind(now)
                .bind(id)
                .execute(&state.database)
                .await?;
            sqlx::query("DELETE FROM runner_pool_repositories WHERE repository_id=?")
                .bind(id)
                .execute(&state.database)
                .await?;
            sqlx::query(
                r#"UPDATE runner_pools SET
                   repository_id=(SELECT repository_id FROM runner_pool_repositories membership
                     WHERE membership.pool_id=runner_pools.id ORDER BY created_at,repository_id LIMIT 1),
                   installation_id=COALESCE((SELECT repo.installation_id
                     FROM runner_pool_repositories membership JOIN repositories repo ON repo.id=membership.repository_id
                     WHERE membership.pool_id=runner_pools.id ORDER BY membership.created_at,repo.id LIMIT 1),installation_id),
                   paused=CASE WHEN NOT EXISTS (SELECT 1 FROM runner_pool_repositories membership
                     WHERE membership.pool_id=runner_pools.id) THEN 1 ELSE paused END,
                   state=CASE WHEN state='deleting' THEN state WHEN NOT EXISTS (SELECT 1 FROM runner_pool_repositories membership
                     WHERE membership.pool_id=runner_pools.id) THEN 'draining' ELSE 'updating' END,
                   configuration_version=configuration_version+1,updated_at=?
                   WHERE scope='repository' AND (repository_id=? OR EXISTS (
                     SELECT 1 FROM runners runner WHERE runner.pool_id=runner_pools.id
                       AND runner.target_repository_id=? AND runner.deleted_at IS NULL))"#,
            )
                .bind(now)
                .bind(id)
                .bind(id)
                .execute(&state.database)
                .await?;
        }
    }
    Ok(())
}

/// Create or refresh a `repositories` row from a webhook's own embedded `repository` object.
///
/// Org-scope pools (unlike repository-scope pools) never select individual repositories, so
/// nothing ever calls the API-driven `oauth::upsert_repository` for the repos they cover, and
/// `installation_repositories` is never sent by GitHub for "all repositories" installs either.
/// Every `workflow_run`/`workflow_job` webhook already carries the full repository object, so
/// use that instead of requiring a separate sync step the UI has no way to trigger.
async fn upsert_repository_from_webhook(
    database: &SqlitePool,
    installation_id: i64,
    repository: &Map<String, Value>,
    now: i64,
) -> ApiResult<()> {
    let Some(full_name) = string(repository, "full_name") else {
        return Ok(());
    };
    let Some(id) = i64_value(repository, "id") else {
        return Ok(());
    };
    let (owner, name) = full_name.split_once('/').unwrap_or(("unknown", full_name));
    sqlx::query(
        r#"INSERT INTO repositories (
          id,installation_id,owner,name,full_name,private,archived,default_branch,
          html_url,last_synced_at,created_at,updated_at
        ) VALUES (?,?,?,?,?,?,?,?,?,?,?,?)
        ON CONFLICT(id) DO UPDATE SET installation_id=excluded.installation_id,
          owner=excluded.owner,name=excluded.name,full_name=excluded.full_name,
          private=excluded.private,default_branch=excluded.default_branch,
          html_url=excluded.html_url,
          last_synced_at=excluded.last_synced_at,updated_at=excluded.updated_at"#,
    )
    .bind(id)
    .bind(installation_id)
    .bind(owner)
    .bind(name)
    .bind(full_name)
    .bind(bool_value(repository, "private"))
    .bind(bool_value(repository, "archived"))
    .bind(string(repository, "default_branch").unwrap_or("master"))
    .bind(
        string(repository, "html_url")
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| format!("https://github.com/{full_name}")),
    )
    .bind(now)
    .bind(now)
    .bind(now)
    .execute(database)
    .await?;
    Ok(())
}

async fn process_workflow_run(state: &AppState, payload: &Map<String, Value>) -> ApiResult<()> {
    let Some(run) = nested_object(payload, "workflow_run") else {
        return Ok(());
    };
    let (Some(id), Some(repository_id)) = (
        i64_value(run, "id"),
        nested_i64(payload, "repository", "id"),
    ) else {
        return Ok(());
    };
    let now = now_millis();
    let exists = sqlx::query("SELECT 1 FROM repositories WHERE id=?")
        .bind(repository_id)
        .fetch_optional(&state.database)
        .await?;
    if exists.is_none() {
        let (Some(installation_id), Some(repository)) = (
            nested_i64(payload, "installation", "id"),
            nested_object(payload, "repository"),
        ) else {
            return Err(ApiError::Conflict(format!(
                "Repository {repository_id} arrived without enough information to sync it."
            )));
        };
        upsert_repository_from_webhook(&state.database, installation_id, repository, now).await?;
    }
    let status = string(run, "status").unwrap_or("queued");
    let updated_at = date_value(run, "updated_at").unwrap_or(now);
    sqlx::query(
        r#"INSERT INTO workflow_runs (
          id,repository_id,workflow_id,workflow_name,run_number,run_attempt,event,status,
          conclusion,head_branch,head_sha,actor_login,html_url,started_at,completed_at,
          github_created_at,github_updated_at,created_at,updated_at
        ) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)
        ON CONFLICT(id) DO UPDATE SET repository_id=excluded.repository_id,
          workflow_id=excluded.workflow_id,workflow_name=excluded.workflow_name,
          run_number=excluded.run_number,run_attempt=excluded.run_attempt,event=excluded.event,
          status=excluded.status,conclusion=excluded.conclusion,head_branch=excluded.head_branch,
          head_sha=excluded.head_sha,actor_login=excluded.actor_login,html_url=excluded.html_url,
          started_at=excluded.started_at,completed_at=excluded.completed_at,
          github_created_at=excluded.github_created_at,
          github_updated_at=excluded.github_updated_at,updated_at=excluded.updated_at
        WHERE excluded.run_attempt>=workflow_runs.run_attempt"#,
    )
    .bind(id)
    .bind(repository_id)
    .bind(i64_value(run, "workflow_id"))
    .bind(
        string(run, "name")
            .or_else(|| string(run, "display_title"))
            .unwrap_or("Workflow"),
    )
    .bind(i64_value(run, "run_number").unwrap_or_default())
    .bind(i64_value(run, "run_attempt").unwrap_or(1))
    .bind(string(run, "event").unwrap_or("unknown"))
    .bind(status)
    .bind(string(run, "conclusion"))
    .bind(string(run, "head_branch"))
    .bind(string(run, "head_sha").unwrap_or("unknown"))
    .bind(nested_string(run, "actor", "login"))
    .bind(string(run, "html_url").unwrap_or(""))
    .bind(date_value(run, "run_started_at"))
    .bind((status == "completed").then_some(updated_at))
    .bind(date_value(run, "created_at").unwrap_or(now))
    .bind(updated_at)
    .bind(now)
    .bind(now)
    .execute(&state.database)
    .await?;
    finish_earlier_attempts(&state.database, id, now).await?;
    Ok(())
}

async fn process_workflow_job(
    database: &SqlitePool,
    action: Option<&str>,
    payload: &Map<String, Value>,
) -> ApiResult<()> {
    let Some(job) = nested_object(payload, "workflow_job") else {
        return Ok(());
    };
    let (Some(id), Some(run_id)) = (i64_value(job, "id"), i64_value(job, "run_id")) else {
        return Ok(());
    };
    let now = now_millis();
    if sqlx::query("SELECT 1 FROM workflow_runs WHERE id=?")
        .bind(run_id)
        .fetch_optional(database)
        .await?
        .is_none()
    {
        insert_placeholder_run(database, payload, job, run_id, now).await?;
    }
    let status = string(job, "status").or(action).unwrap_or("queued");
    // The category is bound for a new row only: the `ON CONFLICT` update
    // below never touches it (#197, W-15). So a job row that already exists
    // is not classified again: every later event for the job skips the rules.
    let category = {
        let mut connection = database.acquire().await?;
        let exists = sqlx::query("SELECT 1 FROM workflow_jobs WHERE id=?")
            .bind(id)
            .fetch_optional(&mut *connection)
            .await?
            .is_some();
        let labels = job
            .get("labels")
            .and_then(Value::as_array)
            .map(|labels| {
                labels
                    .iter()
                    .filter_map(|label| label.as_str().map(str::to_owned))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        if exists {
            None
        } else {
            category_for_insert(
                &mut connection,
                &NewJob {
                    job_name: string(job, "name"),
                    labels: &labels,
                    origin: JobOrigin::GitHubRun(run_id),
                },
                now,
            )
            .await
        }
    };
    sqlx::query(concat!(
        r#"INSERT INTO workflow_jobs (
          id,run_id,name,status,conclusion,runner_id,runner_name,runner_group_id,
          runner_group_name,labels,html_url,started_at,completed_at,created_at,updated_at,
          category
        ) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)
        ON CONFLICT(id) DO UPDATE SET status=excluded.status,conclusion=excluded.conclusion,
          runner_id=excluded.runner_id,runner_name=excluded.runner_name,
          runner_group_id=excluded.runner_group_id,runner_group_name=excluded.runner_group_name,
          labels=excluded.labels,started_at=excluded.started_at,
          completed_at=excluded.completed_at,updated_at="#,
        gridops_core::job_reported_at!()
    ))
    .bind(id)
    .bind(run_id)
    .bind(string(job, "name").unwrap_or("Job"))
    .bind(status)
    .bind(string(job, "conclusion"))
    .bind(i64_value(job, "runner_id"))
    .bind(string(job, "runner_name"))
    .bind(i64_value(job, "runner_group_id"))
    .bind(string(job, "runner_group_name"))
    .bind(job.get("labels").unwrap_or(&Value::Null).to_string())
    .bind(string(job, "html_url").unwrap_or(""))
    .bind(date_value(job, "started_at"))
    .bind(date_value(job, "completed_at"))
    .bind(now)
    .bind(now)
    .bind(category.map(|category| category.as_str()))
    .execute(database)
    .await?;
    record_job_report(database, id, i64_value(job, "run_attempt"), now).await?;
    reopen_run_for_newer_attempt(database, run_id, job, status, now).await?;
    // A job of a newer attempt means the earlier attempts are over (#33); a
    // late event of an earlier attempt is finished again, and says nothing
    // about a runner or the queue now.
    finish_earlier_attempts(database, run_id, now).await?;
    if status != "completed"
        && sqlx::query_scalar::<_, String>("SELECT status FROM workflow_jobs WHERE id=?")
            .bind(id)
            .fetch_one(database)
            .await?
            == "completed"
    {
        return Ok(());
    }
    let runner = associate_runner_with_job(
        database,
        id,
        status,
        i64_value(job, "runner_id"),
        string(job, "runner_name"),
        now,
    )
    .await?;
    sqlx::query(
        "INSERT INTO runner_events (id,runner_id,pool_id,level,event,message,metadata,created_at) VALUES (?,?,?,'info',?,?,?,?)",
    )
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(runner.as_ref().map(|runner| &runner.0))
    .bind(runner.as_ref().map(|runner| &runner.1))
    .bind(format!("Workflow job {}", action.unwrap_or(status)))
    .bind(format!(
        "{} · run {run_id}",
        string(job, "name").unwrap_or("Job")
    ))
    .bind(json!({ "jobId": id, "runId": run_id, "labels": job.get("labels") }).to_string())
    .bind(now)
    .execute(database)
    .await?;
    if status == "queued" {
        scale_for_queued_job(database, payload, job, now).await?;
    }
    Ok(())
}

/// A re-run reuses the run id and bumps `run_attempt`. GitHub sends the run's `requested` event
/// and the new attempt's job events independently, so a job can arrive while the run row still
/// reads `completed` from the earlier attempt, which hides every job of the re-run from the
/// scaler and the queue (#133). A live job of a newer attempt therefore reopens the run itself;
/// a late event of the same or an earlier attempt never does.
async fn reopen_run_for_newer_attempt(
    database: &SqlitePool,
    run_id: i64,
    job: &Map<String, Value>,
    job_status: &str,
    now: i64,
) -> ApiResult<()> {
    let Some(attempt) = i64_value(job, "run_attempt") else {
        return Ok(());
    };
    if job_status == "completed" {
        return Ok(());
    }
    let run_status = if job_status == "in_progress" {
        "in_progress"
    } else {
        "queued"
    };
    sqlx::query(
        "UPDATE workflow_runs SET run_attempt=?,status=?,conclusion=NULL,completed_at=NULL,updated_at=? WHERE id=? AND run_attempt<?",
    )
    .bind(attempt)
    .bind(run_status)
    .bind(now)
    .bind(run_id)
    .bind(attempt)
    .execute(database)
    .await?;
    Ok(())
}

async fn insert_placeholder_run(
    database: &SqlitePool,
    payload: &Map<String, Value>,
    job: &Map<String, Value>,
    run_id: i64,
    now: i64,
) -> ApiResult<()> {
    let repository_id = nested_i64(payload, "repository", "id").ok_or_else(|| {
        ApiError::Conflict(format!(
            "Workflow run {run_id} arrived before its repository was synced."
        ))
    })?;
    if sqlx::query("SELECT 1 FROM repositories WHERE id=?")
        .bind(repository_id)
        .fetch_optional(database)
        .await?
        .is_none()
    {
        let (Some(installation_id), Some(repository)) = (
            nested_i64(payload, "installation", "id"),
            nested_object(payload, "repository"),
        ) else {
            return Err(ApiError::Conflict(format!(
                "Repository {repository_id} arrived without enough information to sync it."
            )));
        };
        upsert_repository_from_webhook(database, installation_id, repository, now).await?;
    }
    let status = string(job, "status").unwrap_or("queued");
    let job_html_url = string(job, "html_url").unwrap_or("");
    let run_html_url = job_html_url
        .split_once("/job/")
        .map_or(job_html_url, |(url, _)| url);
    let created_at = date_value(job, "created_at").unwrap_or(now);
    sqlx::query(
        r#"INSERT INTO workflow_runs (
          id,repository_id,workflow_name,run_number,run_attempt,event,status,conclusion,
          head_branch,head_sha,actor_login,html_url,started_at,completed_at,
          github_created_at,github_updated_at,created_at,updated_at
        ) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?) ON CONFLICT(id) DO NOTHING"#,
    )
    .bind(run_id)
    .bind(repository_id)
    .bind(string(job, "workflow_name").unwrap_or("Workflow"))
    .bind(i64_value(job, "run_number").unwrap_or_default())
    .bind(i64_value(job, "run_attempt").unwrap_or(1))
    .bind(string(job, "event").unwrap_or("unknown"))
    .bind(status)
    .bind(string(job, "conclusion"))
    .bind(string(job, "head_branch"))
    .bind(string(job, "head_sha").unwrap_or("unknown"))
    .bind(nested_string(payload, "sender", "login"))
    .bind(run_html_url)
    .bind(date_value(job, "started_at"))
    .bind(date_value(job, "completed_at"))
    .bind(created_at)
    .bind(now)
    .bind(now)
    .bind(now)
    .execute(database)
    .await?;
    Ok(())
}

/// The autoscaling pools that could take a repository's queued job, in the
/// order they are tried. Binds the repository.
pub(crate) const QUEUE_CANDIDATE_POOLS: &str = concat!(
    r#"SELECT p.id,p.providers,p.labels,EXISTS (SELECT 1 FROM runner_pool_exclusive_labels exclusive WHERE exclusive.pool_id=p.id) AS exclusive_labels,p.desired_count,p.max_count,p.queue_scale_factor,
          COUNT(CASE WHEN r.busy=1 AND r.target_run_id IS NULL
            AND r.status IN ('online','idle','busy') THEN 1 END) AS busy_count
        FROM runner_pools p JOIN repositories event_repo ON event_repo.id=?
        LEFT JOIN runners r ON r.pool_id=p.id AND r.deleted_at IS NULL
        WHERE p.autoscaling_enabled=1 AND p.paused=0 AND (
          EXISTS (SELECT 1 FROM runner_pool_repositories membership
            WHERE membership.pool_id=p.id AND membership.repository_id=event_repo.id) OR
          p.repository_id=event_repo.id OR
          (p.scope='organization' AND p.installation_id=event_repo.installation_id)
        ) GROUP BY p.id
        ORDER BY "#,
    gridops_core::pool_choice_tier!("p"),
    r#",CASE WHEN p.scope='repository' THEN 0 ELSE 1 END,p.created_at,p.id"#,
);

async fn scale_for_queued_job(
    database: &SqlitePool,
    payload: &Map<String, Value>,
    job: &Map<String, Value>,
    now: i64,
) -> ApiResult<()> {
    let Some(repository_id) = nested_i64(payload, "repository", "id") else {
        return Ok(());
    };
    let requested_labels = array(job, "labels")
        .iter()
        .filter_map(Value::as_str)
        .map(ToOwned::to_owned)
        .collect::<Vec<_>>();
    // A label of the job's own run stands for the pool label in it (#409).
    let pool_labels = i64_value(job, "run_id").map_or_else(
        || requested_labels.clone(),
        |run_id| gridops_core::per_run::requested_labels(&requested_labels, run_id).pool_labels,
    );
    // Choose-first pools, then unmarked, then choose-last (#310); within a
    // tier, repository pools before organization pools, then age.
    let candidates = sqlx::query(QUEUE_CANDIDATE_POOLS)
        .bind(repository_id)
        .fetch_all(database)
        .await?;
    for candidate in candidates {
        let providers: Vec<String> =
            serde_json::from_str(candidate.get::<&str, _>("providers")).unwrap_or_default();
        let labels: Vec<String> =
            serde_json::from_str(candidate.get::<&str, _>("labels")).unwrap_or_default();
        if compatible_runner_provider(
            &providers,
            &pool_labels,
            &labels,
            candidate.get::<bool, _>("exclusive_labels"),
        )
        .is_none()
        {
            continue;
        }
        let pool_id = candidate.get::<String, _>("id");
        let desired = candidate.get::<i64, _>("desired_count");
        let maximum = candidate.get::<i64, _>("max_count");
        let busy = candidate.get::<i64, _>("busy_count");
        let factor = candidate.get::<i64, _>("queue_scale_factor");
        let queued = plain_queued_jobs(database, &pool_id).await?;
        let provider_capacity =
            provider_capacities(database, &pool_id, &providers, &labels).await?;
        let active = provider_capacity
            .iter()
            .map(|capacity| capacity.active)
            .sum::<i64>();
        let placement_needed = provider_capacity
            .iter()
            .map(|capacity| provider_capacity_deficit(capacity, factor).max(0))
            .sum::<i64>();
        // The desired count is of plain runners. A job for its run's own runner
        // raises nothing: the reconciler's next pass starts it (#409).
        let target = scale_up_target(desired, busy, queued, factor, maximum)
            .max(active.saturating_add(placement_needed))
            .min(maximum);
        if target <= desired {
            return Ok(());
        }
        sqlx::query(
            "UPDATE runner_pools SET desired_count=?,state='scaling',updated_at=? WHERE id=? AND state!='deleting'",
        )
        .bind(target)
        .bind(now)
        .bind(&pool_id)
        .execute(database)
        .await?;
        sqlx::query(
            r#"INSERT INTO runner_events (id,pool_id,level,event,message,metadata,created_at)
               VALUES (?,?,'info','Autoscale requested',?,?,?)"#,
        )
        .bind(uuid::Uuid::new_v4().to_string())
        .bind(&pool_id)
        .bind(format!("Queued job raised desired capacity from {desired} to {target}"))
        .bind(json!({ "jobId": i64_value(job, "id"), "labels": requested_labels, "desiredCount": target }).to_string())
        .bind(now)
        .execute(database)
        .await?;
        sqlx::query(
            r#"INSERT INTO audit_events (id,actor_label,action,target_type,target_id,metadata,created_at)
               VALUES (?,'system','runner_pool.autoscaled','runner_pool',?,?,?)"#,
        )
        .bind(uuid::Uuid::new_v4().to_string())
        .bind(&pool_id)
        .bind(json!({ "jobId": i64_value(job, "id"), "desiredCount": target }).to_string())
        .bind(now)
        .execute(database)
        .await?;
        return Ok(());
    }
    Ok(())
}

async fn verify_signature(
    state: &AppState,
    body: &[u8],
    signature: Option<&str>,
) -> ApiResult<bool> {
    let (Some(secret), Some(signature)) = (
        state
            .github_webhook_secret()
            .await
            .map_err(ApiError::Internal)?,
        signature,
    ) else {
        return Ok(false);
    };
    Ok(verify_signature_with_secret(body, signature, &secret))
}

fn verify_signature_with_secret(body: &[u8], signature: &str, secret: &str) -> bool {
    let Some(hex_signature) = signature.strip_prefix("sha256=") else {
        return false;
    };
    let Ok(supplied) = hex::decode(hex_signature) else {
        return false;
    };
    let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(secret.as_bytes()) else {
        return false;
    };
    mac.update(body);
    mac.verify_slice(&supplied).is_ok()
}

fn required_header(headers: &HeaderMap, name: &'static str) -> ApiResult<String> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(ToOwned::to_owned)
        .ok_or_else(|| ApiError::BadRequest(format!("Missing {name} header.")))
}

fn nested_object<'a>(object: &'a Map<String, Value>, key: &str) -> Option<&'a Map<String, Value>> {
    object.get(key)?.as_object()
}

fn nested_i64(object: &Map<String, Value>, key: &str, nested_key: &str) -> Option<i64> {
    nested_object(object, key).and_then(|value| i64_value(value, nested_key))
}

fn nested_string<'a>(
    object: &'a Map<String, Value>,
    key: &str,
    nested_key: &str,
) -> Option<&'a str> {
    nested_object(object, key).and_then(|value| string(value, nested_key))
}

fn string<'a>(object: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    object.get(key)?.as_str()
}

fn i64_value(object: &Map<String, Value>, key: &str) -> Option<i64> {
    object.get(key)?.as_i64()
}

fn bool_value(object: &Map<String, Value>, key: &str) -> bool {
    object.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn date_value(object: &Map<String, Value>, key: &str) -> Option<i64> {
    string(object, key)
        .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
        .map(|value| value.timestamp_millis())
}

fn array<'a>(object: &'a Map<String, Value>, key: &str) -> &'a [Value] {
    object
        .get(key)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

// #140: GitLab Job Hook tests, driven through the real routers.
#[cfg(test)]
mod gitlab_tests;

// #342: acknowledge first, the background processor and the sweep (T-owned mount).
#[cfg(test)]
mod sweep_tests;

// #190's contract test (#197-owned mount, D-3(e)).
#[cfg(test)]
mod category_contract_tests;

// #409: per-run labels (T-owned mount).
#[cfg(test)]
mod per_run_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Context as _;
    use gridops_core::connect_database_path;

    #[test]
    fn payload_helpers_reject_wrong_types() -> Result<(), &'static str> {
        let value = json!({ "number": 42, "text": "yes", "array": ["one"] });
        let object = value.as_object().ok_or("test payload was not an object")?;
        assert_eq!(i64_value(object, "number"), Some(42));
        assert_eq!(string(object, "text"), Some("yes"));
        assert_eq!(array(object, "array").len(), 1);
        assert_eq!(string(object, "number"), None);
        Ok(())
    }

    #[test]
    fn webhook_signatures_are_authenticated() -> Result<(), &'static str> {
        let body = br#"{"zen":"Keep it logically awesome."}"#;
        let mut mac =
            Hmac::<Sha256>::new_from_slice(b"test-secret").map_err(|_| "invalid test key")?;
        mac.update(body);
        let signature = format!("sha256={}", hex::encode(mac.finalize().into_bytes()));
        assert!(verify_signature_with_secret(
            body,
            &signature,
            "test-secret"
        ));
        assert!(!verify_signature_with_secret(
            b"tampered",
            &signature,
            "test-secret"
        ));
        Ok(())
    }

    #[tokio::test]
    async fn workflow_jobs_track_runners_and_drive_autoscaling() -> anyhow::Result<()> {
        let directory_temp = tempfile::Builder::new()
            .prefix("gridops-webhook-test-")
            .tempdir()?;
        let directory = directory_temp.path().to_path_buf();
        let path = directory.join("gridops.sqlite");
        let database = connect_database_path(&path).await?;
        sqlx::raw_sql(
            r#"
            INSERT INTO installations (id,account_id,account_login,account_type,target_type,repository_selection,created_at,updated_at)
              VALUES (1,1,'iamngoni','User','User','all',1,1);
            INSERT INTO repositories (id,installation_id,owner,name,full_name,private,default_branch,html_url,last_synced_at,created_at,updated_at)
              VALUES (10,1,'iamngoni','gridops','iamngoni/gridops',0,'master','https://github.com/iamngoni/gridops',1,1,1);
            INSERT INTO runner_pools (id,installation_id,repository_id,name,scope,labels,image,desired_count,max_count,queue_scale_factor,created_at,updated_at)
              VALUES ('pool-1',1,10,'pool-a','repository','["pool-a"]','runner:latest',1,10,2,1,1);
            INSERT INTO workflow_runs (id,repository_id,workflow_name,run_number,event,status,head_sha,html_url,github_created_at,github_updated_at,created_at,updated_at)
              VALUES (20,10,'CI',1,'push','in_progress','abc123','https://github.com/iamngoni/gridops/actions/runs/20',1,1,1,1);
            INSERT INTO runners (id,pool_id,name,status,created_at,updated_at)
              VALUES ('runner-1','pool-1','pool-a-12345678','online',1,1);
            "#,
        )
        .execute(&database)
        .await?;

        let in_progress = json!({
            "repository": { "id": 10 },
            "workflow_job": {
                "id": 30, "run_id": 20, "name": "build", "status": "in_progress",
                "runner_id": 40, "runner_name": "pool-a-12345678", "runner_group_id": 1,
                "runner_group_name": "Default", "labels": ["self-hosted", "pool-a"],
                "html_url": "https://github.com/iamngoni/gridops/actions/runs/20/job/30",
                "started_at": "2026-07-21T00:00:00Z"
            }
        });
        let in_progress = in_progress
            .as_object()
            .ok_or_else(|| anyhow::anyhow!("test payload is not an object"))?;
        process_workflow_job(&database, Some("in_progress"), in_progress).await?;

        let runner = sqlx::query(
            "SELECT busy,current_job_id,last_job_id,github_runner_id FROM runners WHERE id='runner-1'",
        )
        .fetch_one(&database)
        .await?;
        assert!(runner.get::<bool, _>("busy"));
        assert_eq!(runner.get::<i64, _>("current_job_id"), 30);
        assert_eq!(runner.get::<i64, _>("last_job_id"), 30);
        assert_eq!(runner.get::<i64, _>("github_runner_id"), 40);

        let completed = json!({
            "repository": { "id": 10 },
            "workflow_job": {
                "id": 30, "run_id": 20, "name": "build", "status": "completed",
                "conclusion": "success", "runner_id": 40, "runner_name": "pool-a-12345678",
                "runner_group_id": 1, "runner_group_name": "Default",
                "labels": ["self-hosted", "pool-a"],
                "html_url": "https://github.com/iamngoni/gridops/actions/runs/20/job/30",
                "started_at": "2026-07-21T00:00:00Z", "completed_at": "2026-07-21T00:01:00Z"
            }
        });
        let completed = completed
            .as_object()
            .ok_or_else(|| anyhow::anyhow!("test payload is not an object"))?;
        process_workflow_job(&database, Some("completed"), completed).await?;
        let runner =
            sqlx::query("SELECT busy,current_job_id,last_job_id FROM runners WHERE id='runner-1'")
                .fetch_one(&database)
                .await?;
        assert!(!runner.get::<bool, _>("busy"));
        assert_eq!(runner.try_get::<Option<i64>, _>("current_job_id")?, None);
        assert_eq!(runner.get::<i64, _>("last_job_id"), 30);

        let queued = json!({
            "repository": { "id": 10 },
            "workflow_job": {
                "id": 31, "run_id": 20, "name": "test", "status": "queued",
                "labels": ["self-hosted", "pool-a"],
                "html_url": "https://github.com/iamngoni/gridops/actions/runs/20/job/31"
            }
        });
        let queued = queued
            .as_object()
            .ok_or_else(|| anyhow::anyhow!("test payload is not an object"))?;
        process_workflow_job(&database, Some("queued"), queued).await?;
        process_workflow_job(&database, Some("queued"), queued).await?;
        let desired = sqlx::query_scalar::<_, i64>(
            "SELECT desired_count FROM runner_pools WHERE id='pool-1'",
        )
        .fetch_one(&database)
        .await?;
        let associated_events = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM runner_events WHERE runner_id='runner-1' AND pool_id='pool-1'",
        )
        .fetch_one(&database)
        .await?;
        assert_eq!(desired, 2);
        assert_eq!(associated_events, 2);

        let out_of_order = json!({
            "repository": { "id": 10 }, "sender": { "login": "iamngoni" },
            "workflow_job": {
                "id": 32, "run_id": 21, "run_attempt": 1, "workflow_name": "Release",
                "name": "publish", "status": "queued", "head_branch": "master", "head_sha": "def456",
                "labels": ["self-hosted", "unmatched"],
                "html_url": "https://github.com/iamngoni/gridops/actions/runs/21/job/32",
                "created_at": "2026-07-21T00:02:00Z"
            }
        });
        let out_of_order = out_of_order
            .as_object()
            .ok_or_else(|| anyhow::anyhow!("test payload is not an object"))?;
        process_workflow_job(&database, Some("queued"), out_of_order).await?;
        let placeholder = sqlx::query(
            "SELECT workflow_name,head_branch,head_sha,html_url FROM workflow_runs WHERE id=21",
        )
        .fetch_one(&database)
        .await?;
        assert_eq!(placeholder.get::<String, _>("workflow_name"), "Release");
        assert_eq!(placeholder.get::<String, _>("head_branch"), "master");
        assert_eq!(placeholder.get::<String, _>("head_sha"), "def456");
        assert_eq!(
            placeholder.get::<String, _>("html_url"),
            "https://github.com/iamngoni/gridops/actions/runs/21"
        );

        database.close().await;
        directory_temp.close()?;
        Ok(())
    }

    /// #310, AC2: the webhook raises the first compatible pool in tier order,
    /// first-marked, then unmarked, then last-marked, whatever order the pools
    /// were created in. (Overflow past a full pool is ownership's and the
    /// reconciler's, as before.)
    #[tokio::test]
    async fn a_queued_job_raises_a_choose_first_pool_before_unmarked_and_choose_last_pools()
    -> anyhow::Result<()> {
        let directory_temp = tempfile::Builder::new()
            .prefix("gridops-webhook-test-")
            .tempdir()?;
        let directory = directory_temp.path().to_path_buf();
        let database = connect_database_path(&directory.join("gridops.sqlite")).await?;
        sqlx::raw_sql(
            r#"
            INSERT INTO installations (id,account_id,account_login,account_type,target_type,repository_selection,created_at,updated_at)
              VALUES (1,1,'octo-org','Organization','Organization','all',1,1);
            INSERT INTO repositories (id,installation_id,owner,name,full_name,private,default_branch,html_url,last_synced_at,created_at,updated_at)
              VALUES (10,1,'octo-org','app','octo-org/app',0,'main','https://github.com/octo-org/app',1,1,1);
            INSERT INTO workflow_runs (id,repository_id,workflow_name,run_number,event,status,head_sha,html_url,github_created_at,github_updated_at,created_at,updated_at)
              VALUES (20,10,'CI',1,'push','queued','abc','https://github.com/octo-org/app/actions/runs/20',1,1,1,1);
            INSERT INTO runner_pools (id,installation_id,repository_id,name,scope,labels,image,desired_count,max_count,queue_scale_factor,autoscaling_enabled,created_at,updated_at)
              VALUES
              ('last',1,NULL,'last','organization','["shared"]','runner:latest',0,4,1,1,1,1),
              ('plain',1,NULL,'plain','organization','["shared"]','runner:latest',0,4,1,1,2,2),
              ('first',1,NULL,'first','organization','["shared"]','runner:latest',0,4,1,1,3,3);
            UPDATE runner_pools SET choose_last=1 WHERE id='last';
            UPDATE runner_pools SET choose_first=1 WHERE id='first';
            "#,
        )
        .execute(&database)
        .await?;
        let queue = |id: i64| {
            let database = database.clone();
            async move {
                let payload = json!({
                    "repository": { "id": 10 },
                    "workflow_job": {
                        "id": id, "run_id": 20, "name": format!("build-{id}"), "status": "queued",
                        "labels": ["self-hosted", "shared"],
                        "html_url": format!("https://github.com/octo-org/app/actions/runs/20/job/{id}"),
                    }
                });
                let payload = payload
                    .as_object()
                    .cloned()
                    .ok_or_else(|| anyhow::anyhow!("test payload is not an object"))?;
                process_workflow_job(&database, Some("queued"), &payload).await?;
                anyhow::Ok(())
            }
        };
        let desired = || {
            sqlx::query_as::<_, (String, i64)>(
                "SELECT id,desired_count FROM runner_pools ORDER BY id",
            )
            .fetch_all(&database)
        };

        // The first-marked pool, created last, is the one raised.
        queue(30).await?;
        assert_eq!(
            desired().await?,
            [
                ("first".to_owned(), 1),
                ("last".to_owned(), 0),
                ("plain".to_owned(), 0)
            ]
        );

        // With no first-marked pool to raise, the unmarked pool is raised
        // and the last-marked pool, though older, is not.
        sqlx::query("UPDATE runner_pools SET paused=1,desired_count=0 WHERE id='first'")
            .execute(&database)
            .await?;
        queue(31).await?;
        let after = desired().await?;
        assert_eq!(
            after
                .iter()
                .find(|(id, _)| id == "last")
                .map(|(_, count)| *count),
            Some(0),
            "{after:?}"
        );
        assert!(
            after.iter().any(|(id, count)| id == "plain" && *count > 0),
            "{after:?}"
        );

        database.close().await;
        directory_temp.close()?;
        Ok(())
    }

    /// #33: a re-run keeps the run id. When a job of attempt 2 arrives, the
    /// attempt-1 job whose completion was missed is finished instead of
    /// staying queued, and a late redelivery of its old event cannot bring it
    /// back.
    #[tokio::test]
    async fn a_newer_attempts_job_finishes_the_earlier_attempts_open_jobs() -> anyhow::Result<()> {
        let directory_temp = tempfile::Builder::new()
            .prefix("gridops-webhook-test-")
            .tempdir()?;
        let directory = directory_temp.path().to_path_buf();
        let database = connect_database_path(&directory.join("gridops.sqlite")).await?;
        sqlx::raw_sql(
            r#"
            INSERT INTO installations (id,account_id,account_login,account_type,target_type,repository_selection,created_at,updated_at)
              VALUES (1,1,'octo','User','User','all',1,1);
            INSERT INTO repositories (id,installation_id,owner,name,full_name,private,default_branch,html_url,last_synced_at,created_at,updated_at)
              VALUES (10,1,'octo','app','octo/app',0,'main','https://github.com/octo/app',1,1,1);
            INSERT INTO workflow_runs (id,repository_id,workflow_name,run_number,run_attempt,event,status,head_sha,html_url,github_created_at,github_updated_at,created_at,updated_at)
              VALUES (20,10,'CI',1,1,'push','in_progress','abc','https://github.com/octo/app/actions/runs/20',1,1,1,1);
            INSERT INTO runner_pools (id,installation_id,repository_id,name,scope,labels,image,desired_count,max_count,created_at,updated_at)
              VALUES ('pool-1',1,10,'linux','repository','["linux"]','runner:latest',0,10,1,1);
            INSERT INTO runners (id,pool_id,name,status,created_at,updated_at)
              VALUES ('runner-1','pool-1','linux-runner','online',1,1);
            "#,
        )
        .execute(&database)
        .await?;
        let job = |id: i64, attempt: Option<i64>, status: &str| {
            let mut job = json!({
                "id": id, "run_id": 20, "name": format!("build-{id}"), "status": status,
                "labels": ["self-hosted", "linux"],
                "html_url": format!("https://github.com/octo/app/actions/runs/20/job/{id}"),
            });
            if let Some(attempt) = attempt {
                job["run_attempt"] = json!(attempt);
            }
            json!({ "repository": { "id": 10 }, "workflow_job": job })
        };
        let deliver = |payload: Value| {
            let database = database.clone();
            async move {
                let payload = payload
                    .as_object()
                    .cloned()
                    .ok_or_else(|| anyhow::anyhow!("test payload is not an object"))?;
                process_workflow_job(&database, Some("queued"), &payload).await?;
                anyhow::Ok(())
            }
        };
        let status = |id: i64| {
            sqlx::query_as::<_, (String, Option<String>, Option<i64>, Option<i64>)>(
                "SELECT job.status,job.conclusion,sync.run_attempt,sync.confirmed_at
                   FROM workflow_jobs job LEFT JOIN workflow_job_sync sync ON sync.job_id=job.id
                  WHERE job.id=?",
            )
            .bind(id)
            .fetch_one(&database)
        };

        deliver(job(30, Some(1), "queued")).await?;
        let (queued, _, attempt, confirmed) = status(30).await?;
        assert_eq!((queued.as_str(), attempt), ("queued", Some(1)));
        let confirmed_at_first = confirmed.ok_or_else(|| anyhow::anyhow!("not confirmed"))?;

        // Attempt 2 starts while the attempt-1 job is still listed as queued.
        deliver(job(31, Some(2), "queued")).await?;
        let (finished, conclusion, _, confirmed) = status(30).await?;
        assert_eq!(finished, "completed");
        // GitHub did not say how it ended, so no outcome is made up, and the
        // time GitHub last reported it stays what it was.
        assert_eq!(conclusion, None);
        assert_eq!(confirmed, Some(confirmed_at_first));
        assert_eq!(status(31).await?.0, "queued");

        // A late redelivery of the attempt-1 event does not reopen it, nor
        // ask for capacity, nor tie up a runner; an event without an attempt
        // keeps the one already known.
        let desired = || {
            sqlx::query_scalar::<_, i64>("SELECT desired_count FROM runner_pools WHERE id='pool-1'")
                .fetch_one(&database)
        };
        let desired_before = desired().await?;
        deliver(job(30, Some(1), "queued")).await?;
        assert_eq!(status(30).await?.0, "completed");
        assert_eq!(desired().await?, desired_before);
        let mut late_start = job(30, Some(1), "in_progress");
        late_start["workflow_job"]["runner_name"] = json!("linux-runner");
        deliver(late_start).await?;
        assert_eq!(status(30).await?.0, "completed");
        let busy = sqlx::query_scalar::<_, bool>("SELECT busy FROM runners WHERE id='runner-1'")
            .fetch_one(&database)
            .await?;
        assert!(!busy);
        deliver(job(31, None, "queued")).await?;
        assert_eq!(status(31).await?.2, Some(2));

        // A job recorded before attempts were stored is left to the
        // reconciler's check with GitHub.
        sqlx::raw_sql(
            "UPDATE workflow_jobs SET status='queued' WHERE id=30;
             UPDATE workflow_job_sync SET run_attempt=NULL WHERE job_id=30;",
        )
        .execute(&database)
        .await?;
        deliver(job(32, Some(3), "queued")).await?;
        assert_eq!(status(30).await?.0, "queued");
        assert_eq!(status(31).await?.0, "completed");

        database.close().await;
        directory_temp.close()?;
        Ok(())
    }

    /// A queued job's row says since when `GridOps` knows that it is queued
    /// (#405, #409), whatever GitHub's own times are: from a late event, from
    /// now; after an approval, from the event that queued it. An event that only
    /// repeats it changes nothing, unless the time stored is no sound one.
    #[tokio::test]
    async fn a_queued_jobs_row_says_since_when_it_is_known_to_be_queued() -> anyhow::Result<()> {
        const MINUTE: i64 = 60_000;
        let directory_temp = tempfile::Builder::new()
            .prefix("gridops-webhook-test-")
            .tempdir()?;
        let directory = directory_temp.path().to_path_buf();
        let database = connect_database_path(&directory.join("gridops.sqlite")).await?;
        sqlx::raw_sql(
            r#"
            INSERT INTO installations (id,account_id,account_login,account_type,target_type,repository_selection,created_at,updated_at)
              VALUES (1,1,'octo','User','User','all',1,1);
            INSERT INTO repositories (id,installation_id,owner,name,full_name,private,default_branch,html_url,last_synced_at,created_at,updated_at)
              VALUES (10,1,'octo','app','octo/app',0,'main','https://github.com/octo/app',1,1,1);
            "#,
        )
        .execute(&database)
        .await?;
        let deliver = async |id: i64, status: &str| {
            let old = chrono::DateTime::from_timestamp_millis(now_millis() - 10 * MINUTE)
                .context("a time")?
                .to_rfc3339();
            let payload = json!({
                "repository": { "id": 10 },
                "workflow_job": {
                    "id": id, "run_id": 20, "name": "unit tests", "status": status,
                    "labels": ["self-hosted", "linux"],
                    "html_url": "https://github.com/octo/app/actions/runs/20/job/30",
                    "created_at": old, "started_at": old
                }
            });
            let payload = payload.as_object().context("an object")?;
            process_workflow_job(&database, Some(status), payload).await?;
            anyhow::Ok(())
        };
        // How long the row says the job has been in its status.
        let queued_for = async |id: i64| {
            let since: i64 = sqlx::query_scalar("SELECT updated_at FROM workflow_jobs WHERE id=?")
                .bind(id)
                .fetch_one(&database)
                .await?;
            anyhow::Ok(now_millis() - since)
        };
        let set = async |id: i64, at: i64| {
            sqlx::query("UPDATE workflow_jobs SET created_at=?,updated_at=? WHERE id=?")
                .bind(at)
                .bind(at)
                .bind(id)
                .execute(&database)
                .await
        };

        deliver(30, "queued").await?;
        assert!(queued_for(30).await? < MINUTE, "a late event of a new job");

        deliver(31, "waiting").await?;
        set(31, now_millis() - 10 * MINUTE).await?;
        deliver(31, "queued").await?;
        assert!(queued_for(31).await? < MINUTE, "approved just now");

        for (what, at) in [
            ("missing", 0),
            ("in the future", now_millis() + 60 * MINUTE),
        ] {
            set(30, at).await?;
            deliver(30, "queued").await?;
            let age = queued_for(30).await?;
            assert!((0..MINUTE).contains(&age), "a time that is {what}: {age}");
        }

        set(30, now_millis() - 10 * MINUTE).await?;
        for _ in 0..2 {
            deliver(30, "queued").await?;
        }
        assert!(
            queued_for(30).await? >= 10 * MINUTE,
            "an event that repeats it makes an old job new"
        );
        database.close().await;
        directory_temp.close()?;
        Ok(())
    }

    /// #197 (W-15): a new job's category is bound once, in `VALUES`; a later
    /// event for the same job never changes the stored one, whatever the
    /// classifier would say now.
    #[tokio::test]
    async fn a_later_job_event_keeps_the_stored_category() -> anyhow::Result<()> {
        let directory_temp = tempfile::Builder::new()
            .prefix("gridops-webhook-test-")
            .tempdir()?;
        let directory = directory_temp.path().to_path_buf();
        let database = connect_database_path(&directory.join("gridops.sqlite")).await?;
        sqlx::raw_sql(
            r#"
            INSERT INTO installations (id,account_id,account_login,account_type,target_type,repository_selection,created_at,updated_at)
              VALUES (1,1,'octo','User','User','all',1,1);
            INSERT INTO repositories (id,installation_id,owner,name,full_name,private,default_branch,html_url,last_synced_at,created_at,updated_at)
              VALUES (10,1,'octo','app','octo/app',0,'main','https://github.com/octo/app',1,1,1);
            INSERT INTO workflow_runs (id,repository_id,workflow_name,run_number,event,status,head_sha,html_url,github_created_at,github_updated_at,created_at,updated_at)
              VALUES (20,10,'CI',1,'push','in_progress','abc','https://github.com/octo/app/actions/runs/20',1,1,1,1);
            "#,
        )
        .execute(&database)
        .await?;
        let event = |status: &str| {
            json!({
                "repository": { "id": 10 },
                "workflow_job": {
                    "id": 30, "run_id": 20, "name": "unit tests", "status": status,
                    "labels": ["self-hosted", "linux"],
                    "html_url": "https://github.com/octo/app/actions/runs/20/job/30",
                    "started_at": "2026-07-21T00:00:00Z"
                }
            })
        };
        let queued = event("queued");
        let queued = queued
            .as_object()
            .ok_or_else(|| anyhow::anyhow!("test payload is not an object"))?;
        process_workflow_job(&database, Some("queued"), queued).await?;
        sqlx::query("UPDATE workflow_jobs SET category='deploy' WHERE id=30")
            .execute(&database)
            .await?;
        let mut completed = event("completed");
        completed["workflow_job"]["conclusion"] = json!("success");
        completed["workflow_job"]["completed_at"] = json!("2026-07-21T00:01:00Z");
        let completed = completed
            .as_object()
            .ok_or_else(|| anyhow::anyhow!("test payload is not an object"))?;
        process_workflow_job(&database, Some("completed"), completed).await?;
        let (status, category) = sqlx::query_as::<_, (String, Option<String>)>(
            "SELECT status,category FROM workflow_jobs WHERE id=30",
        )
        .fetch_one(&database)
        .await?;
        assert_eq!(status, "completed", "the event was applied");
        assert_eq!(
            category.as_deref(),
            Some("deploy"),
            "the stored category is kept"
        );

        database.close().await;
        directory_temp.close()?;
        Ok(())
    }
}
