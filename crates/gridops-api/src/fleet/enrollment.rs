//! Enrollment HTTP routes expose each plaintext code or credential once.
//! Retries and status reads contain metadata only; writes delegate atomic policy checks to core.

use axum::{
    Json,
    extract::{FromRequestParts, State},
    http::{StatusCode, request::Parts},
    response::{IntoResponse, Response},
};
use gridops_core::fleet::{
    Architecture, CiTargetId, ExecutionOs, Generation, HostId, NonNilUuid, PlacementId, Revision,
    limits,
    protocol::{
        browser::{BoundedItems, ErrorCode},
        primitives::{BrowserCounter, IdempotencyKey, Sha256Digest, WireTimestamp},
        query::HostReadV1,
    },
    registry::{
        ApproveHost, EnrollmentIssue, EnrollmentMetadata, EnrollmentScope, HostRegistration,
        IssueEnrollment, OneTimeSecret, RecoverHost, RecoveryIssue, RegistryService, StartGateLift,
        unconfirmed::UnconfirmedPlacement,
    },
};
use secrecy::{ExposeSecret as _, SecretString};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use uuid::Uuid;

use super::{
    boundary::{
        Approve, CookieOnly, Enroll, FleetJson, FleetPath, FleetUser, FleetWriteUser, Operate,
        Read, Recover, Retire, context,
    },
    error::{FleetApiError, RequestContext},
    query::query_error,
};
use crate::state::AppState;

/// Checked HTTP header; it cannot include credentials or arbitrary control bytes.
pub(super) struct RequestKey(IdempotencyKey);

impl RequestKey {
    pub(super) fn into_string(self) -> String {
        self.0.as_str().to_owned()
    }
}

impl FromRequestParts<AppState> for RequestKey {
    type Rejection = FleetApiError;
    async fn from_request_parts(parts: &mut Parts, _: &AppState) -> Result<Self, Self::Rejection> {
        let context = context(parts);
        let mut headers = parts.headers.get_all("idempotency-key").iter();
        let value = headers
            .next()
            .and_then(|value| value.to_str().ok())
            .ok_or_else(|| context.error(ErrorCode::InvalidRequest))?;
        if headers.next().is_some() {
            return Err(context.error(ErrorCode::InvalidRequest));
        }
        IdempotencyKey::parse(value)
            .map(Self)
            .map_err(|_| context.error(ErrorCode::InvalidRequest))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct IssueBody {
    target_ids: BoundedItems<CiTargetId, 64>,
    intended_host_id: Option<HostId>,
    lifetime_minutes: Option<BrowserCounter>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct EnrollBody {
    code: SecretInput,
    name: String,
    host_os: ExecutionOs,
    architecture: Architecture,
    hardware_fingerprint: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct RecoverBody {
    expected_revision: BrowserCounter,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct ApproveBody {
    expected_revision: BrowserCounter,
    expected_inventory_revision: BrowserCounter,
    expected_inventory_digest: Sha256Digest,
    target_ids: BoundedItems<CiTargetId, 64>,
}

#[derive(Serialize)]
#[serde(
    tag = "status",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
enum RecoveryResponse {
    Created {
        enrollment_id: Uuid,
        host_id: HostId,
        code: ReceiptSecret,
        expires_at: WireTimestamp,
    },
    Replay {
        enrollment: EnrollmentStatus,
    },
}

/// Plaintext input is never Debug/Serialize and is zeroized on drop.
pub(super) struct SecretInput(SecretString);
impl SecretInput {
    pub(super) fn expose(&self) -> &str {
        self.0.expose_secret()
    }
}
impl<'de> Deserialize<'de> for SecretInput {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = SecretString::from(String::deserialize(deserializer)?);
        if value.expose_secret().len() != 43
            || !value
                .expose_secret()
                .bytes()
                .all(|ch| ch.is_ascii_alphanumeric() || b"_-".contains(&ch))
        {
            return Err(serde::de::Error::custom("invalid credential encoding"));
        }
        Ok(Self(value))
    }
}

/// This wrapper is confined to the noncacheable one-time receipt response.
struct ReceiptSecret(OneTimeSecret);
impl Serialize for ReceiptSecret {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.0.expose())
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct EnrollmentStatus {
    enrollment_id: Uuid,
    expires_at: WireTimestamp,
    consumed_at: Option<WireTimestamp>,
    revoked_at: Option<WireTimestamp>,
    consumed_host_id: Option<HostId>,
}

impl EnrollmentStatus {
    fn from_metadata(
        value: &EnrollmentMetadata,
        context: RequestContext,
    ) -> Result<Self, FleetApiError> {
        Ok(Self {
            enrollment_id: value.id,
            expires_at: WireTimestamp::from_millis(value.expires_at)
                .map_err(|_| context.error(ErrorCode::ContractRange))?,
            consumed_at: value
                .consumed_at
                .map(WireTimestamp::from_millis)
                .transpose()
                .map_err(|_| context.error(ErrorCode::ContractRange))?,
            revoked_at: value
                .revoked_at
                .map(WireTimestamp::from_millis)
                .transpose()
                .map_err(|_| context.error(ErrorCode::ContractRange))?,
            consumed_host_id: value.consumed_host_id,
        })
    }
}

#[derive(Serialize)]
#[serde(
    tag = "status",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
enum IssueResponse {
    Created {
        enrollment_id: Uuid,
        code: ReceiptSecret,
        expires_at: WireTimestamp,
    },
    Replay {
        enrollment: EnrollmentStatus,
    },
}

#[derive(Serialize)]
struct EnrollmentResponse {
    host_id: HostId,
    credential_id: Uuid,
    credential_generation: Generation,
    credential: ReceiptSecret,
}

pub(super) async fn issue(
    State(state): State<AppState>,
    context: RequestContext,
    user: FleetWriteUser<Enroll>,
    key: RequestKey,
    FleetJson(body): FleetJson<IssueBody>,
) -> Result<Response, FleetApiError> {
    let scope = EnrollmentScope::new(body.target_ids.as_slice().iter().copied())
        .map_err(|_| context.error(ErrorCode::InvalidRequest))?;
    let ttl_millis = body
        .lifetime_minutes
        .map(|minutes| {
            let value = minutes.get();
            if value > 60 {
                return Err(context.error(ErrorCode::InvalidRequest));
            }
            i64::try_from(value * 60_000).map_err(|_| context.error(ErrorCode::InvalidRequest))
        })
        .transpose()?;
    let result = RegistryService::new(state.database, state.vault)
        .issue_enrollment(
            user.principal(),
            IssueEnrollment {
                idempotency_key: key.into_string(),
                scope,
                intended_host_id: body.intended_host_id,
                ttl_millis,
            },
        )
        .await
        .map_err(|error| context.registry_error(&error))?;
    Ok(match result {
        EnrollmentIssue::Created(value) => (
            StatusCode::CREATED,
            Json(IssueResponse::Created {
                enrollment_id: value.id,
                code: ReceiptSecret(value.code),
                expires_at: WireTimestamp::from_millis(value.expires_at)
                    .map_err(|_| context.error(ErrorCode::ContractRange))?,
            }),
        )
            .into_response(),
        EnrollmentIssue::Replay(value) => Json(IssueResponse::Replay {
            enrollment: EnrollmentStatus::from_metadata(&value, context)?,
        })
        .into_response(),
    })
}

pub(super) async fn status(
    State(state): State<AppState>,
    context: RequestContext,
    user: FleetUser<Read>,
    FleetPath(id): FleetPath<NonNilUuid>,
) -> Result<Response, FleetApiError> {
    let value = RegistryService::new(state.database, state.vault)
        .enrollment_status(user.principal(), id.as_uuid())
        .await
        .map_err(|error| context.registry_error(&error))?;
    Ok(Json(EnrollmentStatus::from_metadata(&value, context)?).into_response())
}

pub(super) async fn revoke(
    State(state): State<AppState>,
    context: RequestContext,
    user: FleetWriteUser<Enroll>,
    FleetPath(id): FleetPath<NonNilUuid>,
) -> Result<Response, FleetApiError> {
    RegistryService::new(state.database, state.vault)
        .revoke_enrollment(user.principal(), id.as_uuid())
        .await
        .map_err(|error| context.registry_error(&error))?;
    Ok(StatusCode::OK.into_response())
}

pub(super) async fn consume(
    State(state): State<AppState>,
    context: RequestContext,
    FleetJson(body): FleetJson<EnrollBody>,
) -> Result<Response, FleetApiError> {
    let registration = HostRegistration::new(
        body.name,
        body.host_os,
        body.architecture,
        body.hardware_fingerprint,
    )
    .map_err(|_| context.error(ErrorCode::InvalidRequest))?;
    let value = RegistryService::new(state.database, state.vault)
        .consume_enrollment(body.code.expose(), registration)
        .await
        .map_err(|error| context.registry_error(&error))?;
    Ok((
        StatusCode::CREATED,
        Json(EnrollmentResponse {
            host_id: value.host_id,
            credential_id: value.credential_id,
            credential_generation: Generation::new(value.credential_generation)
                .map_err(|_| context.error(ErrorCode::ContractRange))?,
            credential: ReceiptSecret(value.credential),
        }),
    )
        .into_response())
}

pub(super) async fn recover(
    State(state): State<AppState>,
    context: RequestContext,
    user: FleetWriteUser<Recover>,
    key: RequestKey,
    FleetPath(host_id): FleetPath<HostId>,
    FleetJson(body): FleetJson<RecoverBody>,
) -> Result<Response, FleetApiError> {
    let result = RegistryService::new(state.database, state.vault)
        .recover_host(
            user.principal(),
            RecoverHost {
                host_id,
                expected_revision: Revision::new(body.expected_revision.get())
                    .map_err(|_| context.error(ErrorCode::InvalidRequest))?,
                idempotency_key: key.into_string(),
            },
        )
        .await
        .map_err(|error| context.registry_error(&error))?;
    Ok(match result {
        RecoveryIssue::Created(value) => (
            StatusCode::CREATED,
            Json(RecoveryResponse::Created {
                enrollment_id: value.id,
                host_id: value.host_id,
                code: ReceiptSecret(value.code),
                expires_at: WireTimestamp::from_millis(value.expires_at)
                    .map_err(|_| context.error(ErrorCode::ContractRange))?,
            }),
        )
            .into_response(),
        RecoveryIssue::Replay(value) => Json(RecoveryResponse::Replay {
            enrollment: EnrollmentStatus::from_metadata(&value, context)?,
        })
        .into_response(),
    })
}

/// Approval records enrollment scope while leaving execution policy and authority separate.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct LifecycleBody {
    expected_revision: BrowserCounter,
    lifecycle: gridops_core::fleet::domain::HostIntent,
}

pub(super) async fn lifecycle(
    State(state): State<AppState>,
    context: RequestContext,
    user: FleetWriteUser<Operate>,
    FleetPath(host_id): FleetPath<HostId>,
    FleetJson(body): FleetJson<LifecycleBody>,
) -> Result<Response, FleetApiError> {
    let expected_revision = Revision::new(body.expected_revision.get())
        .map_err(|_| context.error(ErrorCode::InvalidRequest))?;
    RegistryService::new(state.database.clone(), state.vault)
        .set_host_lifecycle(user.principal(), host_id, expected_revision, body.lifecycle)
        .await
        .map_err(|error| context.registry_error(&error))?;
    limits::refresh_after_a_change(&state.database).await;
    Ok(StatusCode::OK.into_response())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct RenameBody {
    name: String,
    expected_revision: BrowserCounter,
}

#[derive(Serialize)]
pub(super) struct RenameReceipt {
    name: String,
    revision: i64,
}

/// Changes the name shown for a machine, and nothing else about it (#459).
pub(super) async fn rename(
    State(state): State<AppState>,
    context: RequestContext,
    user: FleetWriteUser<Operate>,
    FleetPath(host_id): FleetPath<HostId>,
    FleetJson(body): FleetJson<RenameBody>,
) -> Result<Json<RenameReceipt>, FleetApiError> {
    let expected_revision = Revision::new(body.expected_revision.get())
        .map_err(|_| context.error(ErrorCode::InvalidRequest))?;
    let renamed = RegistryService::new(state.database, state.vault)
        .rename_host(user.principal(), host_id, expected_revision, &body.name)
        .await
        .map_err(|error| context.registry_error(&error))?;
    Ok(Json(RenameReceipt {
        name: renamed.name,
        revision: renamed.revision,
    }))
}

/// What a start-gate lift did, with the machine's read after it (#397).
#[derive(Serialize)]
#[serde(
    tag = "status",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub(super) enum StartGateLiftResponse {
    Lifted { item: HostReadV1 },
    NotGated { item: HostReadV1 },
}

/// Lifts the machine's start gate now (#397). No body, no expected revision
/// and no idempotency key: a repeat finds no gate and answers `not_gated`.
pub(super) async fn lift_start_gate(
    State(state): State<AppState>,
    context: RequestContext,
    user: FleetWriteUser<Operate>,
    FleetPath(host_id): FleetPath<HostId>,
) -> Result<Json<StartGateLiftResponse>, FleetApiError> {
    let registry = RegistryService::new(state.database, state.vault);
    let outcome = registry
        .lift_start_gate(user.principal(), host_id)
        .await
        .map_err(|error| context.registry_error(&error))?;
    let item = registry
        .get_host(user.principal(), host_id)
        .await
        .map_err(|error| query_error(context, &error))?
        .item;
    Ok(Json(match outcome {
        StartGateLift::Lifted => StartGateLiftResponse::Lifted { item },
        StartGateLift::NotGated => StartGateLiftResponse::NotGated { item },
    }))
}

#[derive(Serialize)]
pub(super) struct UnconfirmedList {
    items: Vec<UnconfirmedPlacement>,
}

pub(super) async fn unconfirmed(
    State(state): State<AppState>,
    context: RequestContext,
    user: FleetUser<Read>,
    FleetPath(host_id): FleetPath<HostId>,
) -> Result<Json<UnconfirmedList>, FleetApiError> {
    let items = RegistryService::new(state.database, state.vault)
        .unconfirmed_placements(user.principal(), host_id)
        .await
        .map_err(|error| context.registry_error(&error))?;
    Ok(Json(UnconfirmedList { items }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct RepairBody {
    placement_ids: BoundedItems<PlacementId, 64>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RepairResponse {
    repaired: Vec<PlacementId>,
}

pub(super) async fn repair_unconfirmed(
    State(state): State<AppState>,
    context: RequestContext,
    user: FleetWriteUser<CookieOnly>,
    FleetPath(host_id): FleetPath<HostId>,
    FleetJson(body): FleetJson<RepairBody>,
) -> Result<Json<RepairResponse>, FleetApiError> {
    let repaired = RegistryService::new(state.database, state.vault)
        .repair_unconfirmed(user.principal(), host_id, body.placement_ids.as_slice())
        .await
        .map_err(|error| context.registry_error(&error))?;
    Ok(Json(RepairResponse { repaired }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct BackendEnabledBody {
    enabled: bool,
}

#[derive(Deserialize)]
pub(super) struct BackendPath {
    host_id: HostId,
    backend_id: gridops_core::fleet::BackendId,
}

pub(super) async fn backend_enabled(
    State(state): State<AppState>,
    context: RequestContext,
    user: FleetWriteUser<Operate>,
    FleetPath(path): FleetPath<BackendPath>,
    FleetJson(body): FleetJson<BackendEnabledBody>,
) -> Result<Response, FleetApiError> {
    RegistryService::new(state.database.clone(), state.vault)
        .set_backend_enabled(
            user.principal(),
            path.host_id,
            path.backend_id,
            body.enabled,
        )
        .await
        .map_err(|error| context.registry_error(&error))?;
    limits::refresh_after_a_change(&state.database).await;
    Ok(StatusCode::OK.into_response())
}

/// The room that may be filled on a machine, and how many runners it may
/// hold prepared but not yet started (#318). Each figure left out is kept.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct BudgetBody {
    cpu_millis: Option<gridops_core::fleet::protocol::primitives::BrowserUint53>,
    memory_mib: Option<gridops_core::fleet::protocol::primitives::BrowserUint53>,
    disk_bytes: Option<gridops_core::fleet::protocol::primitives::BrowserUint53>,
    max_pending_prepares: Option<gridops_core::fleet::protocol::primitives::BrowserUint53>,
}

#[derive(Serialize)]
pub(super) struct BudgetReceipt {
    budget: gridops_core::fleet::registry::BudgetFigures,
}

pub(super) async fn set_budget(
    State(state): State<AppState>,
    context: RequestContext,
    user: FleetWriteUser<Operate>,
    FleetPath(host_id): FleetPath<HostId>,
    FleetJson(body): FleetJson<BudgetBody>,
) -> Result<Json<BudgetReceipt>, FleetApiError> {
    let budget = RegistryService::new(state.database.clone(), state.vault)
        .set_host_budget(
            user.principal(),
            host_id,
            gridops_core::fleet::registry::BudgetChange {
                cpu_millis: body.cpu_millis.map(|value| value.get()),
                memory_mib: body.memory_mib.map(|value| value.get()),
                disk_bytes: body.disk_bytes.map(|value| value.get()),
                max_pending_prepares: body.max_pending_prepares.map(|value| value.get()),
            },
        )
        .await
        .map_err(|error| context.registry_error(&error))?;
    limits::refresh_after_a_change(&state.database).await;
    Ok(Json(BudgetReceipt { budget }))
}

#[derive(Serialize)]
pub(super) struct GrantList {
    items: Vec<gridops_core::fleet::registry::HostGrant>,
}

pub(super) async fn grants(
    State(state): State<AppState>,
    context: RequestContext,
    user: FleetUser<Read>,
    FleetPath(host_id): FleetPath<HostId>,
) -> Result<Json<GrantList>, FleetApiError> {
    let items = RegistryService::new(state.database, state.vault)
        .host_grants(user.principal(), host_id)
        .await
        .map_err(|error| context.registry_error(&error))?;
    Ok(Json(GrantList { items }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct GrantBody {
    allow_schedule: bool,
    allow_native: bool,
    allow_docker_socket: bool,
}

#[derive(Deserialize)]
pub(super) struct GrantPath {
    host_id: HostId,
    target_id: gridops_core::fleet::CiTargetId,
}

pub(super) async fn set_grant(
    State(state): State<AppState>,
    context: RequestContext,
    user: FleetWriteUser<Operate>,
    FleetPath(path): FleetPath<GrantPath>,
    FleetJson(body): FleetJson<GrantBody>,
) -> Result<Response, FleetApiError> {
    RegistryService::new(state.database.clone(), state.vault)
        .set_host_grant(
            user.principal(),
            path.host_id,
            &path.target_id.to_string(),
            body.allow_schedule,
            body.allow_native,
            body.allow_docker_socket,
        )
        .await
        .map_err(|error| context.registry_error(&error))?;
    limits::refresh_after_a_change(&state.database).await;
    Ok(StatusCode::OK.into_response())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct RetireBody {
    expected_revision: BrowserCounter,
}

/// Retires a machine. A session retires as it always has; a token with
/// `fleet:retire` is held by the registry to the guard rails, with the quiet
/// period from `GRIDOPS_TOKEN_RETIRE_MIN_OFFLINE_MINUTES`.
pub(super) async fn retire(
    State(state): State<AppState>,
    context: RequestContext,
    user: FleetWriteUser<Retire>,
    FleetPath(host_id): FleetPath<HostId>,
    FleetJson(body): FleetJson<RetireBody>,
) -> Result<Response, FleetApiError> {
    let expected_revision = Revision::new(body.expected_revision.get())
        .map_err(|_| context.error(ErrorCode::InvalidRequest))?;
    let policy = gridops_core::fleet::registry::RetirePolicy {
        token_min_offline_millis: state.config.token_retire_min_offline_millis(),
    };
    RegistryService::new(state.database.clone(), state.vault)
        .retire_host_with_policy(user.principal(), host_id, expected_revision, policy)
        .await
        .map_err(|error| context.registry_error(&error))?;
    limits::refresh_after_a_change(&state.database).await;
    Ok(StatusCode::OK.into_response())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct DeletedHostReceipt {
    host_id: HostId,
}

/// Deletes a machine that is retired (or never finished enrolling) once
/// nothing live refers to it. The registry names every reason it refuses.
pub(super) async fn delete_host(
    State(state): State<AppState>,
    context: RequestContext,
    user: FleetWriteUser<Operate>,
    FleetPath(host_id): FleetPath<HostId>,
) -> Result<Json<DeletedHostReceipt>, FleetApiError> {
    let deleted = RegistryService::new(state.database, state.vault)
        .delete_host(user.principal(), host_id)
        .await
        .map_err(|error| context.registry_error(&error))?;
    Ok(Json(DeletedHostReceipt {
        host_id: deleted.host_id,
    }))
}

#[derive(Serialize)]
pub(super) struct AgentLogList {
    items: Vec<gridops_core::fleet::registry::logs::StoredAgentLog>,
}

/// The newest lines the host's agent shipped, oldest first.
pub(super) async fn agent_logs(
    State(state): State<AppState>,
    context: RequestContext,
    user: FleetUser<CookieOnly>,
    FleetPath(host_id): FleetPath<HostId>,
) -> Result<Json<AgentLogList>, FleetApiError> {
    let items = RegistryService::new(state.database, state.vault)
        .agent_logs(user.principal(), host_id, 300)
        .await
        .map_err(|error| context.registry_error(&error))?;
    Ok(Json(AgentLogList { items }))
}

pub(super) async fn approve(
    State(state): State<AppState>,
    context: RequestContext,
    user: FleetWriteUser<Approve>,
    FleetPath(host_id): FleetPath<HostId>,
    FleetJson(body): FleetJson<ApproveBody>,
) -> Result<Response, FleetApiError> {
    let request = ApproveHost {
        host_id,
        expected_revision: Revision::new(body.expected_revision.get())
            .map_err(|_| context.error(ErrorCode::InvalidRequest))?,
        expected_inventory_revision: body.expected_inventory_revision.get(),
        expected_inventory_digest: body.expected_inventory_digest.into(),
        scope: EnrollmentScope::new(body.target_ids.as_slice().iter().copied())
            .map_err(|_| context.error(ErrorCode::InvalidRequest))?,
    };
    RegistryService::new(state.database, state.vault)
        .approve_host(user.principal(), request)
        .await
        .map_err(|error| context.registry_error(&error))?;
    Ok(StatusCode::OK.into_response())
}
