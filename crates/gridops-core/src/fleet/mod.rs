//! Durable fleet-domain identifiers, lifecycle values, and authorization.

mod admission;
pub mod authorization;
pub mod capabilities;
pub mod cursor;
pub mod domain;
pub mod empty_places;
pub mod failure;
pub mod ids;
pub mod limits;
pub mod placement;
pub mod protocol;
pub mod registry;
pub mod retry;
pub mod server_restart;
pub mod service;
pub mod start_health;
mod store;
pub mod targets;
pub mod warm_runner;
pub mod work_folder;
pub mod workload;

pub use failure::{PlacementFailure, PlacementFailureReason};
pub use work_folder::{
    DEFAULT_WORK_FOLDER, EXTERNALS_CACHE_ROOT, SHARED_RUNNERS_ROOT, SHARED_WORK_ROOT,
    job_work_folder, shared_runner_root, shared_work_folder,
};

pub use service::{
    FleetError, FleetService, OperationStatus, Submission, SubmissionState, SubmitIntent,
    WorkloadKind,
};

pub use authorization::{
    AuthorizationError, AuthorizationProof, Capability, DockerSocketProof, ExecuteSandboxProof,
    GrantSnapshot, InteractiveSessionProof, NativeExecutionProof, OwnedFixPlacement, Principal,
    SessionGrantSnapshot,
};
pub use domain::{
    AllocationReleaseError, AllocationState, Architecture, BackendReadiness, BitbucketConnectionId,
    CiPlatform, CiTarget, DelayedStartExclusion, EnrollmentState, ExecutionOs, ExternalId,
    ExternalIdError, Freshness, GitlabConnectionId, HostIntent, HostLifecycle, IntegrityState,
    LifecycleAxis, LifecycleTransitionError, LifecycleValidationError, NonNilTargetUuid,
    PlacementOwnership, PlacementState, PressureState, ProvenLocalAbsence, ProviderCleanupState,
    ResourceAmount, ResourceError, ResourceRequest, RuntimeKind,
};
pub use ids::{
    AllocationId, BackendId, CiTargetId, CommandId, CounterError, CounterKind, FleetIdParseError,
    FleetTextError, Generation, HostEpoch, HostId, MAX_COUNTER, NilFleetUuid, NonNilUuid,
    OperationId, PlacementId, ProfileId, ResourceDomainId, Revision, SessionId, UpstreamText,
    WorkloadId,
};

/// Creates the fleet control plane on first start. An existing row keeps its
/// incarnation and readiness, so restarts never invalidate agent sessions.
///
/// Its protocol range is raised to the newest version this build speaks
/// (#381), never lowered: a build rolled back to an older version still finds
/// version 1 in the range, which is all an older build negotiates.
pub async fn ensure_control_plane(pool: &sqlx::SqlitePool) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO fleet_control_plane
         (singleton,incarnation,readiness,schema_version,protocol_min,protocol_max,updated_at)
         VALUES (1,?,'active',1,1,?,?)
         ON CONFLICT(singleton) DO UPDATE SET protocol_max=excluded.protocol_max,updated_at=excluded.updated_at
          WHERE fleet_control_plane.protocol_max < excluded.protocol_max",
    )
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(i64::from(protocol::inventory::PROTOCOL_CURRENT))
    .bind(crate::now_millis())
    .execute(pool)
    .await?;
    Ok(())
}
