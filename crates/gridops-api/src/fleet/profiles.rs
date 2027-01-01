//! Fleet targets and pool fleet settings. A pool runs on fleet hosts once it
//! has enabled platforms (one execution profile each). Only system administrators can read or change
//! these, because they decide which machines run which repositories' jobs.

use axum::{Json, extract::State};
use gridops_core::fleet::{
    FleetError, Principal, limits,
    protocol::browser::ErrorCode,
    targets::{self, FleetSettings, FleetSettingsInput, TargetSummary},
    workload::{self, FleetWorkload},
};
use serde::{Deserialize, Serialize};

use super::{
    boundary::{FleetJson, FleetPath, FleetUser, FleetWriteUser, Operate, Read},
    empty_places::{self, WaitingBesideEmptyPlaces},
    error::{FleetApiError, RequestContext},
    query_boundary::FleetQuery,
};
use crate::state::AppState;

#[derive(Serialize)]
pub(super) struct Targets {
    items: Vec<TargetSummary>,
}

#[derive(Serialize)]
pub(super) struct ProfileResponse {
    item: Option<FleetSettings>,
}

#[derive(Deserialize)]
pub(super) struct PoolPath {
    pool_id: String,
}

pub(super) async fn targets(
    State(state): State<AppState>,
    context: RequestContext,
    user: FleetUser<Read>,
) -> Result<Json<Targets>, FleetApiError> {
    require_admin(&state, &context, user.principal()).await?;
    let items = targets::list_targets(&state.database)
        .await
        .map_err(|error| fleet_error(context, &error))?;
    Ok(Json(Targets { items }))
}

pub(super) async fn profile(
    State(state): State<AppState>,
    context: RequestContext,
    user: FleetUser<Read>,
    FleetPath(path): FleetPath<PoolPath>,
) -> Result<Json<ProfileResponse>, FleetApiError> {
    require_admin(&state, &context, user.principal()).await?;
    let item = targets::pool_fleet(&state.database, &path.pool_id)
        .await
        .map_err(|error| fleet_error(context, &error))?;
    Ok(Json(ProfileResponse { item }))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct QueueResponse {
    items: Vec<targets::QueuedRunner>,
    blocked_hosts: Vec<targets::BlockedHost>,
}

pub(super) async fn queue(
    State(state): State<AppState>,
    context: RequestContext,
    user: FleetUser<Read>,
    FleetPath(path): FleetPath<PoolPath>,
) -> Result<Json<QueueResponse>, FleetApiError> {
    require_admin(&state, &context, user.principal()).await?;
    let items = targets::pool_queue(&state.database, &path.pool_id)
        .await
        .map_err(|error| fleet_error(context, &error))?;
    let blocked_hosts = targets::pool_blocked_hosts(&state.database, &path.pool_id)
        .await
        .map_err(|error| fleet_error(context, &error))?;
    Ok(Json(QueueResponse {
        items,
        blocked_hosts,
    }))
}

fn invalid_field(context: RequestContext, field: &'static str) -> FleetApiError {
    match gridops_core::fleet::UpstreamText::new(field) {
        Ok(field) => context.error_with_details(
            ErrorCode::InvalidRequest,
            gridops_core::fleet::protocol::browser::ErrorDetails::InvalidField { field },
        ),
        Err(_) => context.error(ErrorCode::InvalidRequest),
    }
}

pub(super) async fn save_profile(
    State(state): State<AppState>,
    context: RequestContext,
    user: FleetWriteUser<Operate>,
    FleetPath(path): FleetPath<PoolPath>,
    FleetJson(body): FleetJson<FleetSettingsInput>,
) -> Result<Json<ProfileResponse>, FleetApiError> {
    require_admin(&state, &context, user.principal()).await?;
    // With the built-in runner host off, fleet machines are the only place a
    // pool can run: it must run on them, and cannot be left to the host.
    if !gridops_core::builtin_host::is_enabled(&state.database).await {
        if body.placement != targets::Placement::Machines {
            return Err(invalid_field(context, "placement"));
        }
        if !body.enabled {
            return Err(invalid_field(context, "enabled"));
        }
    }
    let item = targets::save_pool_fleet(&state.database, &path.pool_id, &body)
        .await
        .map_err(|error| match error {
            // The size may be a stored one the body leaves out (#394, #502),
            // so the answer names it.
            FleetError::InvalidRequest(targets::NO_ROOM_FOR_IN_MEMORY_TMP) => {
                invalid_field(context, "inMemoryTmpMib")
            }
            // The setting is the pool's, not in this body: the answer says it.
            FleetError::InvalidRequest(gridops_core::PER_RUN_NEEDS_EPHEMERAL) => context
                .error_with_message(
                    ErrorCode::InvalidRequest,
                    gridops_core::PER_RUN_NEEDS_EPHEMERAL,
                ),
            error => fleet_error(context, &error),
        })?;
    limits::refresh_after_a_change(&state.database).await;
    record_profile_saved(&state, context, user.principal(), &path.pool_id, &body).await?;
    Ok(Json(ProfileResponse { item: Some(item) }))
}

/// The runner counts a pool may scale between.
#[derive(Serialize)]
pub(super) struct Capacity {
    #[serde(rename = "minCount")]
    min: i64,
    #[serde(rename = "desiredCount")]
    desired: i64,
    #[serde(rename = "maxCount")]
    max: i64,
    /// Whether `GridOps` sets the maximum itself, from the places of `machines` (#461).
    automatic: bool,
    /// The active machines the pool may use, with the places each has for it.
    machines: Vec<limits::MachinePlaces>,
    /// The pool's runners that take none of those places, such as on a machine that drains (#492).
    #[serde(rename = "runnersWithoutPlace")]
    runners_without_place: i64,
}

/// [`Capacity`] as it is read: also whether jobs wait while places stand empty (#461), and the
/// places of runners GitHub gives no answer about (#448).
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CapacityRead {
    #[serde(flatten)]
    capacity: Capacity,
    /// `null` when it can't be read now, so it is unknown.
    empty_places: Option<WaitingBesideEmptyPlaces>,
    /// `null` when it can't be read now, so it is unknown.
    silent_runners: Option<limits::UnansweredPlaces>,
}

pub(super) async fn capacity(
    State(state): State<AppState>,
    context: RequestContext,
    user: FleetUser<Read>,
    FleetPath(path): FleetPath<PoolPath>,
) -> Result<Json<CapacityRead>, FleetApiError> {
    require_admin(&state, &context, user.principal()).await?;
    let capacity = read_capacity(&state, &context, &path.pool_id)
        .await?
        .ok_or_else(|| context.error(ErrorCode::NotFound))?;
    let now = gridops_core::now_millis();
    let empty_places = empty_places::of_pool(&state.database, &path.pool_id, now)
        .await
        .inspect_err(
            |error| tracing::warn!(pool_id = %path.pool_id, %error, "could not read the pool's empty places"),
        )
        .ok();
    let silent_runners = limits::unanswered_places(&state.database, &path.pool_id)
        .await
        .inspect_err(
            |error| tracing::warn!(pool_id = %path.pool_id, %error, "could not read the places of runners GitHub gives no answer about"),
        )
        .ok();
    Ok(Json(CapacityRead {
        capacity,
        empty_places,
        silent_runners,
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CapacityInput {
    #[serde(rename = "minCount")]
    min: i64,
    #[serde(rename = "desiredCount")]
    desired: i64,
    /// A fixed maximum. Left out when `automatic` is on.
    #[serde(rename = "maxCount")]
    max: Option<i64>,
    /// `true`: `GridOps` sets the maximum itself (#461).
    #[serde(default)]
    automatic: bool,
}

/// Set a pool's runner counts, with a fixed maximum or an automatic one. Runners above the new count are not stopped:
/// ephemeral runners finish their job and are not replaced, so the pool
/// drains down to the new count on its own.
pub(super) async fn save_capacity(
    State(state): State<AppState>,
    context: RequestContext,
    user: FleetWriteUser<Operate>,
    FleetPath(path): FleetPath<PoolPath>,
    FleetJson(body): FleetJson<CapacityInput>,
) -> Result<Json<Capacity>, FleetApiError> {
    require_admin(&state, &context, user.principal()).await?;
    let database_down = |_| context.error(ErrorCode::DependencyUnavailable);
    if !(0 <= body.min
        && body.min <= body.desired
        && body.desired <= body.max.unwrap_or(limits::MAX_AUTOMATIC)
        && body.max.unwrap_or(0) <= limits::MAX_POOL_RUNNERS
        && body.automatic == body.max.is_none())
    {
        return Err(context.error(ErrorCode::InvalidRequest));
    }
    let Some(before) = read_capacity(&state, &context, &path.pool_id).await? else {
        return Err(context.error(ErrorCode::NotFound));
    };
    // A repository pool keeps a runner for each of its repositories, as the
    // browser route requires.
    let repositories: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM runner_pool_repositories WHERE pool_id=?")
            .bind(&path.pool_id)
            .fetch_one(&state.database)
            .await
            .map_err(database_down)?;
    let scope: String = sqlx::query_scalar("SELECT scope FROM runner_pools WHERE id=?")
        .bind(&path.pool_id)
        .fetch_one(&state.database)
        .await
        .map_err(database_down)?;
    if scope == "repository" && body.max.is_some_and(|max| repositories > max) {
        return Err(context.error(ErrorCode::InvalidRequest));
    }
    let now = gridops_core::now_millis();
    let mut tx = state
        .database
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(database_down)?;
    let fleet_down = |error: FleetError| fleet_error(context, &error);
    let on_machines = limits::set_automatic(&mut tx, &path.pool_id, body.automatic, now)
        .await
        .map_err(fleet_down)?;
    if body.automatic && !on_machines {
        return Err(context.error(ErrorCode::InvalidRequest));
    }
    let max = match body.max {
        Some(max) => max,
        None => limits::current_limit(&mut tx, &path.pool_id, body.min)
            .await
            .map_err(fleet_down)?,
    };
    let saved = sqlx::query(
        "UPDATE runner_pools SET min_count=?,desired_count=?,max_count=?,updated_at=?
          WHERE id=? AND state!='deleting'",
    )
    .bind(body.min)
    .bind(body.desired)
    .bind(max)
    .bind(now)
    .bind(&path.pool_id)
    .execute(&mut *tx)
    .await
    .map_err(database_down)?;
    // The pool was there a moment ago: it is being deleted, or just was.
    if saved.rows_affected() == 0 {
        return Err(context.error(ErrorCode::RevisionConflict));
    }
    tx.commit().await.map_err(database_down)?;
    let after = read_capacity(&state, &context, &path.pool_id)
        .await?
        .ok_or_else(|| context.error(ErrorCode::NotFound))?;
    record_capacity_saved(
        &state,
        context,
        user.principal(),
        &path.pool_id,
        &before,
        &after,
    )
    .await?;
    Ok(Json(after))
}

async fn read_capacity(
    state: &AppState,
    context: &RequestContext,
    pool_id: &str,
) -> Result<Option<Capacity>, FleetApiError> {
    let row: Option<(i64, i64, i64)> =
        sqlx::query_as("SELECT min_count,desired_count,max_count FROM runner_pools WHERE id=?")
            .bind(pool_id)
            .fetch_optional(&state.database)
            .await
            .map_err(|_| context.error(ErrorCode::DependencyUnavailable))?;
    let Some((min, desired, max)) = row else {
        return Ok(None);
    };
    let mut connection = state
        .database
        .acquire()
        .await
        .map_err(|_| context.error(ErrorCode::DependencyUnavailable))?;
    let fleet_down = |error: FleetError| fleet_error(*context, &error);
    let machines = limits::machine_places(&mut connection, pool_id)
        .await
        .map_err(fleet_down)?;
    Ok(Some(Capacity {
        min,
        desired,
        max,
        automatic: limits::is_automatic(&mut *connection, pool_id)
            .await
            .map_err(fleet_down)?,
        runners_without_place: limits::runners_without_place(&mut connection, pool_id, &machines)
            .await
            .map_err(fleet_down)?,
        machines,
    }))
}

async fn record_capacity_saved(
    state: &AppState,
    context: RequestContext,
    principal: &Principal,
    pool_id: &str,
    before: &Capacity,
    after: &Capacity,
) -> Result<(), FleetApiError> {
    let Some(user_id) = principal.user_id() else {
        return Ok(());
    };
    let login: Option<String> = sqlx::query_scalar("SELECT login FROM users WHERE id=?")
        .bind(user_id)
        .fetch_optional(&state.database)
        .await
        .map_err(|_| context.error(ErrorCode::DependencyUnavailable))?;
    sqlx::query(
        r#"INSERT INTO audit_events (id,actor_user_id,actor_label,action,target_type,target_id,metadata,created_at)
           VALUES (?,?,?,'fleet.pool.capacity_saved','runner_pool',?,?,?)"#,
    )
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(user_id)
    .bind(login.unwrap_or_else(|| user_id.to_owned()))
    .bind(pool_id)
    .bind(
        serde_json::json!({
            "from": {"min": before.min, "desired": before.desired, "max": before.max, "automatic": before.automatic},
            "to": {"min": after.min, "desired": after.desired, "max": after.max, "automatic": after.automatic},
        })
        .to_string(),
    )
    .bind(gridops_core::now_millis())
    .execute(&state.database)
    .await
    .map_err(|_| context.error(ErrorCode::DependencyUnavailable))?;
    Ok(())
}

/// Every other admin change to pool/runner/installation state is logged in
/// `audit_events` (pool settings, host enrollment/approval, GitHub app events);
/// a fleet execution profile save is exactly the kind of change you'd most
/// want in that trail, so it must be too.
async fn record_profile_saved(
    state: &AppState,
    context: RequestContext,
    principal: &Principal,
    pool_id: &str,
    body: &FleetSettingsInput,
) -> Result<(), FleetApiError> {
    let Some(user_id) = principal.user_id() else {
        return Ok(());
    };
    let login: Option<String> = sqlx::query_scalar("SELECT login FROM users WHERE id=?")
        .bind(user_id)
        .fetch_optional(&state.database)
        .await
        .map_err(|_| context.error(ErrorCode::DependencyUnavailable))?;
    sqlx::query(
        r#"INSERT INTO audit_events (id,actor_user_id,actor_label,action,target_type,target_id,metadata,created_at)
           VALUES (?,?,?,'fleet.pool.profile_saved','runner_pool',?,?,?)"#,
    )
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(user_id)
    .bind(login.unwrap_or_else(|| user_id.to_owned()))
    .bind(pool_id)
    .bind(
        serde_json::json!({
            "enabled": body.enabled,
            "placement": body.placement,
            "mode": body.mode,
            "platformCount": body.platforms.len(),
            "hostIds": body.host_ids,
            "exclusiveLabels": body.exclusive_labels,
            "inMemoryTmp": body.in_memory_tmp,
            "inMemoryTmpMib": body.in_memory_tmp_mib,
            "firstOnSharedMachines": body.first_on_shared_machines,
        })
        .to_string(),
    )
    .bind(gridops_core::now_millis())
    .execute(&state.database)
    .await
    .map_err(|_| context.error(ErrorCode::DependencyUnavailable))?;
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WorkloadParams {
    window: Option<String>,
}

/// Each machine's runners, CPU load and memory over the last day, week or
/// month, for the overview.
pub(super) async fn workload(
    State(state): State<AppState>,
    context: RequestContext,
    user: FleetUser<Read>,
    FleetQuery(params): FleetQuery<WorkloadParams>,
) -> Result<Json<FleetWorkload>, FleetApiError> {
    require_admin(&state, &context, user.principal()).await?;
    let (window, bucket) = match params.window.as_deref().unwrap_or("24h") {
        "24h" => (86_400_000, 10 * 60_000),
        "7d" => (7 * 86_400_000, 60 * 60_000),
        "30d" => (30 * 86_400_000, 6 * 60 * 60_000),
        _ => return Err(context.error(ErrorCode::InvalidRequest)),
    };
    workload::fleet_workload(&state.database, gridops_core::now_millis(), window, bucket)
        .await
        .map(Json)
        .map_err(|error| fleet_error(context, &error))
}

/// Refuses anyone but a system administrator (403), as every fleet-wide read
/// here does; the fleet health endpoint uses it too (#197, D-4).
pub(super) async fn require_admin(
    state: &AppState,
    context: &RequestContext,
    principal: &Principal,
) -> Result<(), FleetApiError> {
    let Some(user_id) = principal.user_id() else {
        return Err(context.error(ErrorCode::Forbidden));
    };
    let role: Option<String> = sqlx::query_scalar("SELECT role FROM users WHERE id=?")
        .bind(user_id)
        .fetch_optional(&state.database)
        .await
        .map_err(|_| context.error(ErrorCode::DependencyUnavailable))?;
    if role.as_deref() == Some("admin") {
        Ok(())
    } else {
        Err(context.error(ErrorCode::Forbidden))
    }
}

fn fleet_error(context: RequestContext, error: &FleetError) -> FleetApiError {
    context.error(match error {
        FleetError::NotFound => ErrorCode::NotFound,
        FleetError::Forbidden => ErrorCode::Forbidden,
        FleetError::InvalidRequest(_) | FleetError::InvalidIdentifier(_) => {
            ErrorCode::InvalidRequest
        }
        FleetError::IdempotencyConflict
        | FleetError::StaleProfileRevision
        | FleetError::PoolDeleting => ErrorCode::RevisionConflict,
        _ => {
            tracing::error!(request_id = %context.id(), "fleet profile dependency failed");
            ErrorCode::DependencyUnavailable
        }
    })
}
