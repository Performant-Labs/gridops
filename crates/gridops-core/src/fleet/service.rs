//! Fleet application service: scoped intent submission and operation reads.

use serde::Serialize;
use sha2::{Digest, Sha256};
use sqlx::{Row as _, SqlitePool};
use thiserror::Error;
use uuid::Uuid;

use super::{
    authorization::Principal,
    ids::{CiTargetId, FleetIdParseError, Generation, OperationId, ProfileId, WorkloadId},
    protocol::primitives::IdempotencyKey,
    store,
};

/// The kind of durable workload requested by a caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkloadKind {
    CiRunner,
    FixSandbox,
}

impl WorkloadKind {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::CiRunner => "ci_runner",
            Self::FixSandbox => "fix_sandbox",
        }
    }
}

/// Client input for a workload intent. Resources and host ownership are
/// loaded from the profile and host rows inside the service transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubmitIntent {
    pub idempotency_key: String,
    pub pool_id: String,
    pub profile_id: ProfileId,
    pub target_id: CiTargetId,
    pub workload_id: WorkloadId,
    pub generation: Generation,
    pub kind: WorkloadKind,
    pub agent_run_id: Option<String>,
    pub expected_profile_revision: Option<u64>,
}

/// Result of accepting an intent. A replay keeps the original operation ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubmissionState {
    Queued,
    Replay,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Submission {
    pub operation_id: OperationId,
    pub workload_id: WorkloadId,
    pub generation: Generation,
    pub state: SubmissionState,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OperationStatus {
    pub operation_id: OperationId,
    pub principal_scope: String,
    pub status: String,
    pub reason_code: Option<String>,
    pub workload_id: Option<WorkloadId>,
    pub generation: Option<Generation>,
}

#[derive(Debug, Error)]
pub enum FleetError {
    #[error("database operation failed")]
    Database(#[from] sqlx::Error),
    #[error("invalid fleet identifier: {0}")]
    InvalidIdentifier(String),
    #[error("invalid fleet request: {0}")]
    InvalidRequest(&'static str),
    #[error("fleet operation is not authorized")]
    Forbidden,
    #[error("fleet operation was not found")]
    NotFound,
    #[error("idempotency key was reused with a different request")]
    IdempotencyConflict,
    #[error("profile revision is stale")]
    StaleProfileRevision,
    #[error("runner pool is being deleted")]
    PoolDeleting,
    #[error("fleet admission invariant failed: {0}")]
    Invariant(&'static str),
    #[error("fleet request remains queued: {0}")]
    Queued(&'static str),
    #[error("JSON encoding failed")]
    Json(#[from] serde_json::Error),
}

impl From<FleetIdParseError> for FleetError {
    fn from(value: FleetIdParseError) -> Self {
        Self::InvalidIdentifier(value.to_string())
    }
}

#[derive(Debug, Clone)]
pub struct FleetService {
    pool: SqlitePool,
}

impl FleetService {
    #[must_use]
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    /// Tries to place up to `limit` queued intents, oldest first. Intents
    /// without a fitting host stay queued with their reason recorded.
    pub async fn admit_queued(
        &self,
        controller: &Principal,
        limit: usize,
    ) -> Result<super::admission::SliceReport, FleetError> {
        super::admission::run_slice(
            &self.pool,
            controller,
            super::admission::ScanLimit::new(limit)?,
        )
        .await
    }

    /// Cancels a queued intent that was never placed, e.g. because no host
    /// had room before the reconciler gave up on it.
    pub async fn cancel_queued(
        &self,
        operation_id: &str,
        reason: &str,
    ) -> Result<bool, FleetError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let cancelled = cancel_queued_in(&mut tx, operation_id, reason).await?;
        tx.commit().await?;
        Ok(cancelled)
    }

    /// [`FleetService::cancel_queued`] for a runner nobody needs any more
    /// (#409): its row fails with `failure` in the same transaction, so there
    /// is never a runner on the way whose start request is gone, nor a request
    /// that takes a machine's room for a runner that is (#295).
    pub async fn withdraw_queued(
        &self,
        operation_id: &str,
        reason: &str,
        failure: &str,
    ) -> Result<bool, FleetError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let cancelled = withdraw_queued_in(&mut tx, operation_id, reason, failure).await?;
        tx.commit().await?;
        Ok(cancelled)
    }

    #[must_use]
    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    pub async fn submit_intent(
        &self,
        principal: &Principal,
        request: SubmitIntent,
    ) -> Result<Submission, FleetError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let submission = submit_intent_in(&mut tx, principal, request).await?;
        tx.commit().await?;
        Ok(submission)
    }

    pub async fn load_operation(
        &self,
        principal: &Principal,
        operation_id: OperationId,
    ) -> Result<OperationStatus, FleetError> {
        let mut tx = self.pool.begin().await?;
        let Some(operation) = store::operation_by_id(&mut tx, &operation_id.to_string()).await?
        else {
            return Err(FleetError::NotFound);
        };
        let Some(intent) = store::intent_for_operation(&mut tx, &operation.id).await? else {
            return Err(FleetError::NotFound);
        };
        // The original principal scope is an audit attribute, not a lasting
        // capability.  Current resource authorization controls status reads.
        ensure_operation_access(&mut tx, principal, &intent).await?;
        let workload_id = parse_id::<WorkloadId>(&intent.workload_id)?;
        let generation = Generation::new(
            u64::try_from(intent.generation)
                .map_err(|_| FleetError::Invariant("invalid stored workload generation"))?,
        )
        .map_err(|_| FleetError::Invariant("invalid stored workload generation"))?;
        tx.commit().await?;
        Ok(OperationStatus {
            operation_id,
            principal_scope: operation.principal_scope,
            status: operation.status,
            reason_code: operation.reason_code,
            workload_id: Some(workload_id),
            generation: Some(generation),
        })
    }

    #[cfg(test)]
    pub(crate) async fn run_scheduling_slice(
        &self,
        controller: &Principal,
        limit: super::admission::ScanLimit,
    ) -> Result<super::admission::SliceReport, FleetError> {
        super::admission::run_slice(&self.pool, controller, limit).await
    }
}

/// Cancels a start request that waits for a machine and has no placement.
async fn cancel_queued_in(
    connection: &mut sqlx::SqliteConnection,
    operation_id: &str,
    reason: &str,
) -> Result<bool, FleetError> {
    let now = crate::now_millis();
    let changed = sqlx::query(
            "UPDATE workload_intents SET status='cancelled',reason_code=?,updated_at=?
              WHERE id=? AND status='queued'
                AND NOT EXISTS (SELECT 1 FROM workload_placements p WHERE p.intent_id=workload_intents.id)",
        )
        .bind(reason)
        .bind(now)
        .bind(operation_id)
        .execute(&mut *connection)
        .await?
        .rows_affected();
    if changed == 1 {
        sqlx::query("UPDATE fleet_operations SET status='cancelled',updated_at=? WHERE id=? AND status='queued'")
                .bind(now)
                .bind(operation_id)
                .execute(&mut *connection)
                .await?;
    }
    Ok(changed == 1)
}

/// [`FleetService::withdraw_queued`] inside the caller's transaction, so that a
/// caller can record what takes the runner's place in the same commit.
///
/// # Errors
/// A write failed.
pub async fn withdraw_queued_in(
    connection: &mut sqlx::SqliteConnection,
    operation_id: &str,
    reason: &str,
    failure: &str,
) -> Result<bool, FleetError> {
    let cancelled = cancel_queued_in(connection, operation_id, reason).await?;
    if cancelled {
        sqlx::query(
            "UPDATE runners SET status='failed',failure_reason=?,updated_at=?
              WHERE id=(SELECT workload_id FROM workload_intents WHERE id=?) AND status='starting'",
        )
        .bind(failure)
        .bind(crate::now_millis())
        .bind(operation_id)
        .execute(connection)
        .await?;
    }
    Ok(cancelled)
}

/// Accepts an intent inside the caller's transaction, so a caller can create
/// what the intent is for in the same commit. See
/// [`FleetService::submit_intent`].
pub(crate) async fn submit_intent_in(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    principal: &Principal,
    request: SubmitIntent,
) -> Result<Submission, FleetError> {
    validate_request(&request)?;
    let identity = PrincipalIdentity::from_principal(principal)?;
    let request_hash = request_hash(&request)?;
    if let Some(existing) =
        store::operation_by_key(tx, &identity.scope, &request.idempotency_key).await?
    {
        if existing.request_hash != request_hash {
            return Err(FleetError::IdempotencyConflict);
        }
        let Some(intent) = store::intent_for_operation(tx, &existing.id).await? else {
            return Err(FleetError::NotFound);
        };
        // Replay is idempotent with respect to the original request, but
        // authorization is always evaluated against current policy.
        ensure_operation_access(tx, principal, &intent).await?;
        return Ok(Submission {
            operation_id: parse_id::<OperationId>(&existing.id)?,
            workload_id: request.workload_id,
            generation: request.generation,
            state: SubmissionState::Replay,
        });
    }

    ensure_profile_and_target(tx, &request).await?;
    ensure_target_identity(tx, &request).await?;
    ensure_pool_access(tx, principal, &request.pool_id).await?;
    ensure_target_access(tx, principal, &request.target_id.to_string()).await?;
    ensure_workload_policy(tx, principal, &request).await?;

    let duplicate_generation: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM workload_intents WHERE workload_id=? AND generation=?",
    )
    .bind(request.workload_id.to_string())
    .bind(
        i64::try_from(request.generation.get())
            .map_err(|_| FleetError::InvalidRequest("generation exceeds SQLite integer"))?,
    )
    .fetch_one(&mut **tx)
    .await?;
    if duplicate_generation != 0 {
        return Err(FleetError::IdempotencyConflict);
    }

    let operation_id = new_id::<OperationId>()?;
    let now = crate::db::now_millis();
    sqlx::query(
        "INSERT INTO fleet_operations
             (id,kind,requested_by_user_id,principal_kind,principal_scope,idempotency_key,
              request_hash,status,created_at,updated_at)
             VALUES (?,?,?,?,?,?,?,'queued',?,?)",
    )
    .bind(operation_id.to_string())
    .bind("submit_workload")
    .bind(identity.user_id.as_deref())
    .bind(identity.kind)
    .bind(&identity.scope)
    .bind(&request.idempotency_key)
    .bind(&request_hash)
    .bind(now)
    .bind(now)
    .execute(&mut **tx)
    .await?;

    sqlx::query(
        "INSERT INTO workload_intents
             (id,workload_id,generation,kind,pool_id,profile_id,target_id,agent_run_id,
              expected_profile_revision,status,created_at,updated_at)
             SELECT ?,?,?,?,?,?,?,?,revision,'queued',?,?
               FROM pool_execution_profiles WHERE id = ? AND pool_id = ?",
    )
    .bind(operation_id.to_string())
    .bind(request.workload_id.to_string())
    .bind(
        i64::try_from(request.generation.get())
            .map_err(|_| FleetError::InvalidRequest("generation exceeds SQLite integer"))?,
    )
    .bind(request.kind.as_str())
    .bind(&request.pool_id)
    .bind(request.profile_id.to_string())
    .bind(request.target_id.to_string())
    .bind(request.agent_run_id.as_deref())
    .bind(now)
    .bind(now)
    .bind(request.profile_id.to_string())
    .bind(&request.pool_id)
    .execute(&mut **tx)
    .await?;

    let inserted: i64 = sqlx::query_scalar("SELECT changes()")
        .fetch_one(&mut **tx)
        .await?;
    if inserted != 1 {
        return Err(FleetError::Invariant(
            "profile disappeared during intent insert",
        ));
    }
    Ok(Submission {
        operation_id,
        workload_id: request.workload_id,
        generation: request.generation,
        state: SubmissionState::Queued,
    })
}

pub(crate) async fn recheck_intent_authorization(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    controller: &Principal,
    intent: &store::IntentRow,
) -> Result<(), FleetError> {
    if !matches!(
        controller,
        Principal::Reconciler | Principal::Autoscaler | Principal::FixAgent
    ) {
        return Err(FleetError::Forbidden);
    }
    let Some(row) =
        sqlx::query("SELECT principal_kind,requested_by_user_id FROM fleet_operations WHERE id=?")
            .bind(&intent.id)
            .fetch_optional(&mut **tx)
            .await?
    else {
        return Err(FleetError::NotFound);
    };
    let principal_kind: String = row.get("principal_kind");
    let requested_by: Option<String> = row.get("requested_by_user_id");
    let principal = match principal_kind.as_str() {
        "user" => Principal::AuthenticatedUser {
            user_id: requested_by.ok_or(FleetError::Forbidden)?,
        },
        "reconciler" => Principal::Reconciler,
        "autoscaler" => Principal::Autoscaler,
        "fix_agent" => Principal::FixAgent,
        _ => return Err(FleetError::Invariant("invalid operation principal")),
    };
    ensure_operation_access(tx, &principal, intent).await?;
    ensure_current_intent_policy(tx, intent, true, &principal).await
}

pub(crate) async fn ensure_operation_access(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    principal: &Principal,
    intent: &store::IntentRow,
) -> Result<(), FleetError> {
    ensure_pool_access(tx, principal, &intent.pool_id).await?;
    ensure_target_access(tx, principal, &intent.target_id).await?;
    ensure_current_intent_policy(tx, intent, false, principal).await?;

    let Some(placement) = sqlx::query("SELECT host_id FROM workload_placements WHERE intent_id=?")
        .bind(&intent.id)
        .fetch_optional(&mut **tx)
        .await?
    else {
        return Ok(());
    };
    let host_id: String = placement.get("host_id");
    let target_grant: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM host_target_grants
          WHERE host_id=? AND target_id=? AND allow_schedule=1 AND revoked_at IS NULL",
    )
    .bind(&host_id)
    .bind(&intent.target_id)
    .fetch_one(&mut **tx)
    .await?;
    if target_grant != 1 {
        return Err(FleetError::Forbidden);
    }
    ensure_target_identity_for_pool(tx, &intent.pool_id, &intent.target_id).await?;
    if let Some(user_id) = principal.user_id() {
        let user_grant: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM host_user_grants
              WHERE host_id=? AND user_id=? AND permission IN ('read','operator','admin')
                AND revoked_at IS NULL",
        )
        .bind(&host_id)
        .bind(user_id)
        .fetch_one(&mut **tx)
        .await?;
        let system_admin: Option<String> = sqlx::query_scalar("SELECT role FROM users WHERE id=?")
            .bind(user_id)
            .fetch_optional(&mut **tx)
            .await?;
        if user_grant != 1 && system_admin.as_deref() != Some("admin") {
            return Err(FleetError::Forbidden);
        }
    }
    Ok(())
}

pub(crate) async fn ensure_current_intent_policy(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    intent: &store::IntentRow,
    admission: bool,
    principal: &Principal,
) -> Result<(), FleetError> {
    ensure_target_identity_for_pool(tx, &intent.pool_id, &intent.target_id).await?;
    let Some((enabled, revision)): Option<(i64, i64)> = sqlx::query_as(
        "SELECT enabled,revision FROM pool_execution_profiles WHERE id=? AND pool_id=?",
    )
    .bind(&intent.profile_id)
    .bind(&intent.pool_id)
    .fetch_optional(&mut **tx)
    .await?
    else {
        return Err(FleetError::NotFound);
    };
    if enabled == 0 {
        // A profile archived because a newer one replaced it is staleness,
        // not policy: say so, so the intent re-plans against the current
        // profile instead of parking as `forbidden`. A pool with no enabled
        // profile at all stays forbidden.
        let superseded: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM pool_execution_profiles
              WHERE pool_id=? AND enabled=1 AND id<>?",
        )
        .bind(&intent.pool_id)
        .bind(&intent.profile_id)
        .fetch_one(&mut **tx)
        .await?;
        if superseded > 0 {
            return Err(FleetError::StaleProfileRevision);
        }
        return Err(FleetError::Forbidden);
    }
    if admission && revision != intent.expected_profile_revision {
        return Err(FleetError::StaleProfileRevision);
    }
    let linked: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM profile_ci_targets
          WHERE profile_id=? AND target_id=? AND enabled=1 AND revoked_at IS NULL",
    )
    .bind(&intent.profile_id)
    .bind(&intent.target_id)
    .fetch_one(&mut **tx)
    .await?;
    if linked != 1 {
        return Err(FleetError::Forbidden);
    }
    if intent.kind == WorkloadKind::FixSandbox.as_str() {
        ensure_fix_run_policy(tx, intent, principal, admission).await?;
    }
    Ok(())
}

#[derive(Debug, Clone)]
struct PrincipalIdentity {
    kind: &'static str,
    scope: String,
    user_id: Option<String>,
}

impl PrincipalIdentity {
    fn from_principal(principal: &Principal) -> Result<Self, FleetError> {
        match principal {
            Principal::AuthenticatedUser { user_id } if !user_id.is_empty() => Ok(Self {
                kind: "user",
                scope: format!("user:{user_id}"),
                user_id: Some(user_id.clone()),
            }),
            Principal::ApiToken { user_id, .. } if !user_id.is_empty() => Ok(Self {
                kind: "user",
                scope: format!("user:{user_id}"),
                user_id: Some(user_id.clone()),
            }),
            Principal::Reconciler => Ok(Self {
                kind: "reconciler",
                scope: "controller:reconciler".to_owned(),
                user_id: None,
            }),
            Principal::Autoscaler => Ok(Self {
                kind: "autoscaler",
                scope: "controller:autoscaler".to_owned(),
                user_id: None,
            }),
            Principal::FixAgent => Ok(Self {
                kind: "fix_agent",
                scope: "controller:fix_agent".to_owned(),
                user_id: None,
            }),
            Principal::AuthenticatedUser { .. } | Principal::ApiToken { .. } => Err(
                FleetError::InvalidRequest("user identity must not be empty"),
            ),
        }
    }
}

fn validate_request(request: &SubmitIntent) -> Result<(), FleetError> {
    IdempotencyKey::parse(request.idempotency_key.clone())
        .map_err(|_| FleetError::InvalidRequest("invalid idempotency key"))?;
    if request.pool_id.is_empty() {
        return Err(FleetError::InvalidRequest("pool ID must not be empty"));
    }
    if request.generation.get() != 1 {
        return Err(FleetError::InvalidRequest(
            "only initial workload generation is supported",
        ));
    }
    if request.expected_profile_revision == Some(0) {
        return Err(FleetError::InvalidRequest(
            "profile revision must be positive",
        ));
    }
    match (request.kind, request.agent_run_id.as_deref()) {
        (WorkloadKind::CiRunner, None) => Ok(()),
        (WorkloadKind::CiRunner, Some(_)) => Err(FleetError::InvalidRequest(
            "CI runner intent cannot carry an agent run",
        )),
        (WorkloadKind::FixSandbox, Some(value)) if !value.is_empty() => Ok(()),
        (WorkloadKind::FixSandbox, _) => Err(FleetError::InvalidRequest(
            "fix sandbox requires an agent run",
        )),
    }
}

async fn ensure_workload_policy(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    principal: &Principal,
    request: &SubmitIntent,
) -> Result<(), FleetError> {
    if request.kind != WorkloadKind::FixSandbox {
        return Ok(());
    }
    let Some((runtime_kind, execution_os)): Option<(String, String)> = sqlx::query_as(
        "SELECT runtime_kind,execution_os FROM pool_execution_profiles WHERE id=? AND pool_id=?",
    )
    .bind(request.profile_id.to_string())
    .bind(&request.pool_id)
    .fetch_optional(&mut **tx)
    .await?
    else {
        return Err(FleetError::NotFound);
    };
    if runtime_kind != "docker" || execution_os != "linux" {
        return Err(FleetError::Forbidden);
    }
    let Some(target_kind): Option<String> =
        sqlx::query_scalar("SELECT kind FROM fleet_ci_targets WHERE id=?")
            .bind(request.target_id.to_string())
            .fetch_optional(&mut **tx)
            .await?
    else {
        return Err(FleetError::NotFound);
    };
    if target_kind != "github_repository" {
        return Err(FleetError::Forbidden);
    }
    ensure_fix_run_row_policy(
        tx,
        &request.pool_id,
        &request.target_id.to_string(),
        request
            .agent_run_id
            .as_deref()
            .ok_or(FleetError::Forbidden)?,
        principal,
        None,
    )
    .await
}

async fn ensure_fix_run_policy(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    intent: &store::IntentRow,
    principal: &Principal,
    admission: bool,
) -> Result<(), FleetError> {
    let Some((runtime_kind, execution_os, target_kind)): Option<(String, String, String)> =
        sqlx::query_as(
            "SELECT p.runtime_kind,p.execution_os,t.kind
               FROM pool_execution_profiles p JOIN fleet_ci_targets t ON t.id=?
              WHERE p.id=? AND p.pool_id=?",
        )
        .bind(&intent.target_id)
        .bind(&intent.profile_id)
        .bind(&intent.pool_id)
        .fetch_optional(&mut **tx)
        .await?
    else {
        return Err(FleetError::NotFound);
    };
    if runtime_kind != "docker" || execution_os != "linux" || target_kind != "github_repository" {
        return Err(FleetError::Forbidden);
    }
    ensure_fix_run_row_policy(
        tx,
        &intent.pool_id,
        &intent.target_id,
        intent
            .agent_run_id
            .as_deref()
            .ok_or(FleetError::Forbidden)?,
        principal,
        Some((&intent.id, admission)),
    )
    .await?;
    Ok(())
}

async fn ensure_fix_run_row_policy(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    _pool_id: &str,
    target_id: &str,
    agent_run_id: &str,
    principal: &Principal,
    current: Option<(&str, bool)>,
) -> Result<(), FleetError> {
    let Some(row) = sqlx::query(
        "SELECT ar.status,ar.cancel_requested,ar.requested_by,
                ar.repository_id AS run_repository_id,
                t.repository_id AS target_repository_id
           FROM agent_runs ar JOIN fleet_ci_targets t ON t.id=?
          WHERE ar.id=?",
    )
    .bind(target_id)
    .bind(agent_run_id)
    .fetch_optional(&mut **tx)
    .await?
    else {
        return Err(FleetError::Forbidden);
    };
    let status: String = row.get("status");
    let cancelled: i64 = row.get("cancel_requested");
    let requested_by: String = row.get("requested_by");
    let run_repository: i64 = row.get("run_repository_id");
    let target_repository: Option<i64> = row.get("target_repository_id");
    if Some(run_repository) != target_repository {
        return Err(FleetError::Forbidden);
    }
    if let Some(user_id) = principal.user_id() {
        if requested_by != *user_id {
            return Err(FleetError::Forbidden);
        }
    }
    let has_current = current.is_some();
    let (current_id, admission) = current.unwrap_or(("", true));
    if admission {
        if !matches!(status.as_str(), "queued" | "running") || cancelled != 0 {
            return Err(FleetError::Forbidden);
        }
        let duplicate: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM workload_intents
              WHERE agent_run_id=? AND status IN ('queued','admitted') AND id != ?",
        )
        .bind(agent_run_id)
        .bind(current_id)
        .fetch_one(&mut **tx)
        .await?;
        if duplicate != 0 {
            return Err(FleetError::IdempotencyConflict);
        }
        if has_current && current_id.is_empty() {
            return Err(FleetError::Invariant("fix intent lacks operation identity"));
        }
    }
    Ok(())
}

async fn ensure_profile_and_target(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    request: &SubmitIntent,
) -> Result<(), FleetError> {
    let Some((revision, enabled)): Option<(i64, i64)> = sqlx::query_as(
        "SELECT revision,enabled FROM pool_execution_profiles WHERE id = ? AND pool_id = ?",
    )
    .bind(request.profile_id.to_string())
    .bind(&request.pool_id)
    .fetch_optional(&mut **tx)
    .await?
    else {
        return Err(FleetError::NotFound);
    };
    if enabled == 0 {
        let superseded: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM pool_execution_profiles
              WHERE pool_id = ? AND enabled=1 AND id<>?",
        )
        .bind(&request.pool_id)
        .bind(request.profile_id.to_string())
        .fetch_one(&mut **tx)
        .await?;
        if superseded > 0 {
            return Err(FleetError::StaleProfileRevision);
        }
        return Err(FleetError::Forbidden);
    }
    if let Some(expected) = request.expected_profile_revision {
        if i64::try_from(expected).ok() != Some(revision) {
            return Err(FleetError::StaleProfileRevision);
        }
    }
    let linked: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM profile_ci_targets
          WHERE profile_id = ? AND target_id = ? AND enabled=1 AND revoked_at IS NULL",
    )
    .bind(request.profile_id.to_string())
    .bind(request.target_id.to_string())
    .fetch_one(&mut **tx)
    .await?;
    if linked != 1 {
        return Err(FleetError::Forbidden);
    }
    Ok(())
}

async fn ensure_target_identity(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    request: &SubmitIntent,
) -> Result<(), FleetError> {
    ensure_target_identity_for_pool(tx, &request.pool_id, &request.target_id.to_string()).await
}

pub(crate) async fn ensure_target_identity_for_pool(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    pool_id: &str,
    target_id: &str,
) -> Result<(), FleetError> {
    // A retired target (#183) is unknown to new work.
    let Some(kind): Option<String> =
        sqlx::query_scalar("SELECT kind FROM fleet_ci_targets WHERE id=? AND retired_at IS NULL")
            .bind(target_id)
            .fetch_optional(&mut **tx)
            .await?
    else {
        return Err(FleetError::NotFound);
    };
    let valid = match kind.as_str() {
        "github_repository" => {
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM fleet_ci_targets t
                  JOIN repositories r ON r.id=t.repository_id
                  JOIN installations ins ON ins.id=t.installation_id
                  WHERE t.id=? AND r.installation_id=t.installation_id
                   AND EXISTS (
                     SELECT 1 FROM runner_pools p
                      WHERE p.id=? AND (
                        (p.repository_id=r.id AND p.installation_id=t.installation_id)
                        OR EXISTS (
                          SELECT 1 FROM runner_pool_repositories pr
                           WHERE pr.pool_id=p.id AND pr.repository_id=r.id
                        )
                      )
                   )",
            )
            .bind(target_id)
            .bind(pool_id)
            .fetch_one(&mut **tx)
            .await?
                != 0
        }
        "github_organization" => {
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM fleet_ci_targets t
                  JOIN installations ins ON ins.id=t.installation_id
                 WHERE t.id=? AND ins.account_id=t.organization_id
                   AND EXISTS (
                     SELECT 1 FROM runner_pool_installations rpi
                      WHERE rpi.pool_id=? AND rpi.installation_id=t.installation_id
                   )",
            )
            .bind(target_id)
            .bind(pool_id)
            .fetch_one(&mut **tx)
            .await?
                != 0
        }
        "bitbucket_workspace" | "bitbucket_repository" => {
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM fleet_ci_targets t
                  JOIN bitbucket_connections bc ON bc.id=t.bitbucket_connection_id
                 WHERE t.id=? AND EXISTS (
                   SELECT 1 FROM runner_pool_bitbucket_connections rpc
                    WHERE rpc.pool_id=? AND rpc.connection_id=bc.id
                 )
                   AND lower(trim(bc.workspace_uuid,'{}'))=lower(trim(t.workspace_uuid,'{}'))",
            )
            .bind(target_id)
            .bind(pool_id)
            .fetch_one(&mut **tx)
            .await?
                != 0
        }
        // #139 D11: the target is the connection's own project or group, and
        // the pool is linked to that connection.
        "gitlab_project" | "gitlab_group" => {
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM fleet_ci_targets t
                  JOIN gitlab_connections gc ON gc.id=t.gitlab_connection_id
                 WHERE t.id=? AND EXISTS (
                   SELECT 1 FROM runner_pool_gitlab_connections rpc
                    WHERE rpc.pool_id=? AND rpc.connection_id=gc.id
                 )
                   AND ((t.kind='gitlab_project' AND gc.scope_kind='project'
                         AND t.gitlab_project_id=gc.scope_id)
                     OR (t.kind='gitlab_group' AND gc.scope_kind='group'
                         AND t.gitlab_group_id=gc.scope_id))",
            )
            .bind(target_id)
            .bind(pool_id)
            .fetch_one(&mut **tx)
            .await?
                != 0
        }
        _ => false,
    };
    if valid {
        Ok(())
    } else {
        Err(FleetError::Forbidden)
    }
}

async fn ensure_pool_access(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    principal: &Principal,
    pool_id: &str,
) -> Result<(), FleetError> {
    let Some(user_id) = principal.user_id() else {
        return Ok(());
    };
    let Some(role) = sqlx::query_scalar::<_, String>("SELECT role FROM users WHERE id=?")
        .bind(user_id)
        .fetch_optional(&mut **tx)
        .await?
    else {
        return Err(FleetError::Forbidden);
    };
    let inaccessible_installation: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM runner_pool_installations rpi
          JOIN installations ins ON ins.id=rpi.installation_id
          LEFT JOIN user_installations ui
            ON ui.user_id=? AND ui.installation_id=rpi.installation_id
         WHERE rpi.pool_id=? AND (
           ins.suspended_at IS NOT NULL OR ui.installation_id IS NULL OR
           (? <> 'admin' AND ui.permission <> 'admin')
         )",
    )
    .bind(user_id)
    .bind(pool_id)
    .bind(&role)
    .fetch_one(&mut **tx)
    .await?;
    let installation_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM runner_pool_installations WHERE pool_id=?")
            .bind(pool_id)
            .fetch_one(&mut **tx)
            .await?;
    if installation_count == 0 || inaccessible_installation != 0 {
        return Err(FleetError::Forbidden);
    }
    let missing_connection: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM runner_pool_bitbucket_connections rpc
          WHERE rpc.pool_id = ? AND NOT EXISTS (
            SELECT 1 FROM bitbucket_user_grants bug
             WHERE bug.connection_id = rpc.connection_id AND bug.user_id = ?
               AND bug.revoked_at IS NULL
               AND (bug.permission='admin' OR ?='admin')
          )",
    )
    .bind(pool_id)
    .bind(user_id)
    .bind(&role)
    .fetch_one(&mut **tx)
    .await?;
    if missing_connection != 0 {
        return Err(FleetError::Forbidden);
    }
    // GitLab has no user grants yet (D11): a pool with GitLab targets is a
    // system administrator's.
    let gitlab_targets: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM runner_pool_gitlab_connections WHERE pool_id=?")
            .bind(pool_id)
            .fetch_one(&mut **tx)
            .await?;
    if gitlab_targets != 0 && role != "admin" {
        return Err(FleetError::Forbidden);
    }
    Ok(())
}

async fn ensure_target_access(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    principal: &Principal,
    target_id: &str,
) -> Result<(), FleetError> {
    let user_id = match principal {
        Principal::AuthenticatedUser { user_id } | Principal::ApiToken { user_id, .. } => {
            Some(user_id.as_str())
        }
        Principal::Reconciler | Principal::Autoscaler | Principal::FixAgent => None,
    };
    let role = if let Some(user_id) = user_id {
        sqlx::query_scalar::<_, String>("SELECT role FROM users WHERE id=?")
            .bind(user_id)
            .fetch_optional(&mut **tx)
            .await?
            .ok_or(FleetError::Forbidden)?
    } else {
        String::new()
    };
    let Some(row) = sqlx::query(
        "SELECT kind,installation_id,bitbucket_connection_id
           FROM fleet_ci_targets WHERE id=?",
    )
    .bind(target_id)
    .fetch_optional(&mut **tx)
    .await?
    else {
        return Err(FleetError::NotFound);
    };
    let kind: String = row.get("kind");
    let allowed = match kind.as_str() {
        "github_repository" | "github_organization" => {
            let installation_id: i64 = row.get("installation_id");
            let suspended: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM installations WHERE id=? AND suspended_at IS NOT NULL",
            )
            .bind(installation_id)
            .fetch_one(&mut **tx)
            .await?;
            if suspended != 0 {
                return Err(FleetError::Forbidden);
            }
            match user_id {
                Some(user_id) => {
                    sqlx::query_scalar::<_, i64>(
                        "SELECT COUNT(*) FROM user_installations ui
                      WHERE ui.user_id=? AND ui.installation_id=?
                        AND (ui.permission='admin' OR ?='admin')",
                    )
                    .bind(user_id)
                    .bind(installation_id)
                    .bind(&role)
                    .fetch_one(&mut **tx)
                    .await?
                        != 0
                }
                None => true,
            }
        }
        "bitbucket_workspace" | "bitbucket_repository" => {
            let connection_id: String = row.get("bitbucket_connection_id");
            match user_id {
                Some(user_id) => {
                    sqlx::query_scalar::<_, i64>(
                        "SELECT COUNT(*) FROM bitbucket_user_grants
                      WHERE user_id=? AND connection_id=? AND revoked_at IS NULL
                        AND (permission='admin' OR ?='admin')",
                    )
                    .bind(user_id)
                    .bind(connection_id)
                    .bind(&role)
                    .fetch_one(&mut **tx)
                    .await?
                        != 0
                }
                None => true,
            }
        }
        // GitLab has no user grants yet (D11): service principals and system
        // administrators only.
        "gitlab_project" | "gitlab_group" => user_id.is_none() || role == "admin",
        _ => false,
    };
    if !allowed {
        return Err(FleetError::Forbidden);
    }
    Ok(())
}

#[derive(Serialize)]
struct CanonicalRequest<'a> {
    pool_id: &'a str,
    profile_id: String,
    target_id: String,
    workload_id: String,
    generation: u64,
    kind: &'static str,
    agent_run_id: Option<&'a str>,
    expected_profile_revision: Option<u64>,
}

fn request_hash(request: &SubmitIntent) -> Result<String, FleetError> {
    let canonical = CanonicalRequest {
        pool_id: &request.pool_id,
        profile_id: request.profile_id.to_string(),
        target_id: request.target_id.to_string(),
        workload_id: request.workload_id.to_string(),
        generation: request.generation.get(),
        kind: request.kind.as_str(),
        agent_run_id: request.agent_run_id.as_deref(),
        expected_profile_revision: request.expected_profile_revision,
    };
    let bytes = serde_json::to_vec(&canonical)?;
    let mut digest = Sha256::new();
    digest.update(bytes);
    Ok(format!("{:x}", digest.finalize()))
}

fn new_id<T>() -> Result<T, FleetError>
where
    T: TryFrom<Uuid, Error = super::ids::NilFleetUuid>,
{
    T::try_from(Uuid::new_v4()).map_err(|error| FleetError::InvalidIdentifier(error.to_string()))
}

fn parse_id<T>(value: &str) -> Result<T, FleetError>
where
    T: std::str::FromStr<Err = FleetIdParseError>,
{
    value.parse().map_err(FleetError::from)
}

/// The reason on a start request that was cancelled because its runner went.
const RUNNER_GONE: &str = "runner_gone";

/// The start request of a runner that still waits for a machine. Binds the
/// runner.
pub(crate) const REQUEST_OF_RUNNER: &str =
    "SELECT id FROM workload_intents WHERE workload_id=? AND status='queued'";

/// Cancels the start request of a runner that is being deleted, if it still
/// waits for a machine (#295). In the caller's transaction, the one that marks
/// the runner deleted: a request without its runner counts as work that waits
/// until it goes. One look-up by the runner.
///
/// # Errors
/// A read or a write failed.
pub async fn cancel_request_of_runner_in(
    connection: &mut sqlx::SqliteConnection,
    runner_id: &str,
) -> Result<(), FleetError> {
    let waiting: Vec<String> = sqlx::query_scalar(REQUEST_OF_RUNNER)
        .bind(runner_id)
        .fetch_all(&mut *connection)
        .await?;
    for request in waiting {
        cancel_queued_in(connection, &request, RUNNER_GONE).await?;
    }
    Ok(())
}

/// How many start requests one write transaction of the sweep cancels.
const SWEEP_BATCH: usize = 100;

/// The start requests that wait for a machine though their runner is deleted or
/// failed. Binds how many.
pub(crate) const REQUESTS_OF_GONE_RUNNERS: &str = concat!(
    "SELECT i.id FROM workload_intents i
      WHERE i.status='queued'
        AND NOT EXISTS (SELECT 1 FROM workload_placements p WHERE p.intent_id=i.id)
        AND ",
    super::admission::runner_is_gone!(),
    " LIMIT ?"
);

impl FleetService {
    /// Cancels every start request that waits though its runner is deleted or
    /// failed, and answers how many (#295): those of a runner that failed or was
    /// deleted by another way than [`cancel_request_of_runner_in`], or before it
    /// existed. Nobody waits for them, so whatever their age. Writes no runner's
    /// row. A runner never comes back from either state, so they are read
    /// before the write lock is taken, and a pass that finds none takes none.
    ///
    /// # Errors
    /// A read or a write failed; the batches before it stay cancelled.
    pub async fn cancel_requests_of_gone_runners(&self) -> Result<usize, FleetError> {
        let mut cancelled = 0;
        loop {
            let gone: Vec<String> = sqlx::query_scalar(REQUESTS_OF_GONE_RUNNERS)
                .bind(i64::try_from(SWEEP_BATCH).unwrap_or(i64::MAX))
                .fetch_all(&self.pool)
                .await?;
            if gone.is_empty() {
                return Ok(cancelled);
            }
            let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
            for request in &gone {
                cancelled += usize::from(cancel_queued_in(&mut tx, request, RUNNER_GONE).await?);
            }
            tx.commit().await?;
            if gone.len() < SWEEP_BATCH {
                return Ok(cancelled);
            }
            // Lets another writer in between two batches.
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }
}

#[cfg(test)]
#[path = "service_gitlab_tests.rs"]
mod gitlab_access_tests;
