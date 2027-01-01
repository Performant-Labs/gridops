//! Private, transactional placement admission.
//!
//! This module performs only local `SQLite` work. Provider registration, agent
//! calls, and runtime side effects happen after the durable prepare command is
//! committed by a later reconciler.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::SqlitePool;
use sqlx::{Row as _, Sqlite, Transaction};
use uuid::Uuid;

use super::{
    authorization::Principal,
    capabilities::{
        BackendCapabilities, BackendIdentity, CurrentAuthority, CurrentProbe, ExecutionRequirement,
        SupportedRunner, TargetKind,
    },
    domain::{
        Architecture, BitbucketConnectionId, CiTarget, ExecutionOs, ExternalId, GitlabConnectionId,
        NonNilTargetUuid, ResourceAmount, ResourceRequest, RuntimeKind,
    },
    ids::{
        AllocationId, AuthoritySessionId, BackendId, CommandId, ControlPlaneIncarnation,
        FleetIdParseError, Generation, HostEpoch, HostId, OperationId, PlacementId, ProfileId,
        Revision, UpstreamText,
    },
    protocol::{
        agent::{
            AgentCommandEnvelope, AgentOperation, CommandScope, ExecutionConfiguration,
            PrepareEnvironment, PreparedWorkload, RunnerMode, in_memory_tmp_fits,
        },
        primitives::{IdempotencyKey, ImageReference, ProtocolVersion, WireTimestamp},
    },
    service::{self, FleetError, WorkloadKind},
    store,
};
use hold::RoomWaits;

#[path = "admission_hold.rs"]
mod hold;

/// How many runners a machine may hold prepared but not yet started (its
/// placements `preparing` or `registering`) unless an operator set its own
/// cap with its budget (`fleet_hosts.max_pending_prepares`, #318).
///
/// The agent runs one command at a time, and a runner's start is allowed
/// 30 s (25 s to be delivered). With a second prepare admitted, the agent
/// takes it the moment the first one's result is in, before the start can be
/// issued, and the start waits for the whole of it. On the lossy host a prepare took 9 to
/// 56 s, and starts expired undelivered behind them. At one, no prepare is
/// ever ahead of a start: the next runner is placed once the previous one's
/// start is issued, and the delivery order (earliest deadline first) hands
/// the agent that start before the next prepare. A machine whose prepares
/// are quick can be given more.
pub const DEFAULT_MAX_PENDING_PREPARES: i64 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ScanLimit(usize);

impl ScanLimit {
    pub(crate) const fn new(value: usize) -> Result<Self, FleetError> {
        if value == 0 || value > 100 {
            Err(FleetError::InvalidRequest(
                "scan limit must be between 1 and 100",
            ))
        } else {
            Ok(Self(value))
        }
    }

    pub(crate) const fn get(self) -> usize {
        self.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SliceReport {
    pub scanned: usize,
    pub admitted: usize,
    pub queued: usize,
}

#[derive(Debug, Clone)]
struct Candidate {
    host_id: String,
    backend_id: String,
    domain_id: String,
    host_epoch: i64,
    authority_session_id: String,
    boot_id: String,
    control_plane_incarnation: String,
    session_id: Option<String>,
    profile_revision: i64,
    cpu_millis: i64,
    memory_mib: i64,
    disk_bytes: i64,
    runtime_kind: String,
    execution_os: String,
    architecture: String,
    mode: String,
    requires_interactive: bool,
    requires_docker_socket: bool,
    labels_json: String,
    config_json: String,
    /// The size of the pool's in-memory `/tmp` (#502), also while it is off.
    in_memory_tmp_mib: u64,
    image: String,
    capabilities_json: String,
    probe_received_at: Option<i64>,
    probe_epoch: Option<i64>,
    probe_session_id: Option<String>,
    probe_boot_id: Option<String>,
    probe_incarnation: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct OperatorConfiguration {
    #[serde(default)]
    network: Option<UpstreamText>,
    /// The pool's `inMemoryTmp` (#394), written by
    /// [`super::targets::save_pool_fleet`] and absent when it is off.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    in_memory_tmp: bool,
    /// The pool's `firstOnSharedMachines` (#461), written the same way. Only
    /// [`QUEUED_SCAN`] and the order of the pool loop read it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    first_on_shared_machines: bool,
    /// The pool's limit is automatic (#461), written by [`super::limits`],
    /// which alone reads it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    automatic_limit: bool,
}

#[derive(Debug, Clone)]
struct DomainRow {
    id: String,
    parent_domain_id: Option<String>,
    cpu_millis: i64,
    memory_mib: i64,
    disk_bytes: i64,
    revision: i64,
}

/// SQL: the runner intent `i` was to start is deleted or failed, so nobody
/// waits for it (#295). False for an intent whose workload has no row in
/// `runners`, such as a fix sandbox. One look-up by the runner's key.
macro_rules! runner_is_gone {
    () => {
        "EXISTS (SELECT 1 FROM runners gone
                         WHERE gone.id=i.workload_id AND gone.status IN ('deleted','failed'))"
    };
}
pub(super) use runner_is_gone;

/// How long a platform of another pool goes without a place before its next
/// request is tried ahead of a pool that is first on shared machines (#461).
macro_rules! turn_after_millis {
    () => {
        "3600000"
    };
}

/// The queued intents a slice looks at, in the order it tries them. Pools take
/// turns: every pool's first waiting intent comes before any pool's second, so
/// one busy pool can't starve the others. Within a pool, intents for a
/// prioritised repository, or for one with a job queued longer than the pool's
/// priority window, go first, but for those made after the intent of a runner for
/// one run that waits for the same platform: its turn comes before theirs (#437).
/// An intent whose runner is gone is left out before the turns are given: such
/// intents filled every slice of a pool, and its new ones were never looked at
/// (#295).
///
/// Of the intents found that way, those of a pool that is first on shared
/// machines (#461) are tried before the others, whatever their age. So that no
/// pool starves, one intent goes ahead of them for each profile of another pool
/// that had none admitted in the last hour. An intent's own age can't tell that:
/// it is given up after [`super::targets::QUEUE_TIMEOUT_MILLIS`] and made anew.
/// The limit is applied before that, so a first pool whose machines are away
/// can't fill the slice. With no such pool in
/// line the order is the one above. `rank` says which of the three an intent is: 0 for a
/// turn ahead of the first pools, 1 for theirs, 2 for the rest. Binds now and the limit;
/// -1 is no limit.
pub(crate) const QUEUED_SCAN: &str = concat!(
    "SELECT waits.*,
            CASE WHEN is_first THEN 1
                 WHEN MAX(is_first) OVER ()
                  AND ROW_NUMBER() OVER (PARTITION BY pool_id,profile_id ORDER BY turn)=1
                  AND NOT EXISTS (SELECT 1 FROM workload_intents placed
                        WHERE placed.status='admitted' AND placed.pool_id=waits.pool_id
                          AND placed.profile_id=waits.profile_id
                          AND placed.created_at > ?1 - ",
    turn_after_millis!(),
    ") THEN 0
                 ELSE 2 END AS rank
       FROM (
         SELECT i.id,i.workload_id,i.generation,i.kind,i.pool_id,i.profile_id,i.target_id,
                i.agent_run_id,i.expected_profile_revision,i.created_at,
                (SELECT o.requested_by_user_id FROM fleet_operations o WHERE o.id=i.id
                ) AS requested_by,
                EXISTS (SELECT 1 FROM pool_execution_profiles first
                         WHERE first.id=i.profile_id
                           AND json_extract(first.config_json,'$.first_on_shared_machines')=1
                ) AS is_first,
                ROW_NUMBER() OVER (
                  PARTITION BY i.pool_id
                  ORDER BY CASE WHEN (EXISTS (
                      SELECT 1 FROM fleet_ci_targets t
                        JOIN runner_pool_priority_repositories flagged
                          ON flagged.pool_id=i.pool_id AND flagged.repository_id=t.repository_id
                       WHERE t.id=i.target_id
                    ) OR EXISTS (
                      SELECT 1 FROM fleet_ci_targets t
                        JOIN workflow_runs wr ON wr.repository_id=t.repository_id
                         AND wr.status IN ('requested','queued','pending','waiting','in_progress')
                        JOIN workflow_jobs wj ON wj.run_id=wr.id AND wj.status='queued'
                       WHERE t.id=i.target_id
                         AND wj.created_at <= ?1 - 60000*COALESCE(
                           (SELECT wait_minutes FROM runner_pool_priorities WHERE pool_id=i.pool_id),10)
                    )) AND NOT EXISTS (
                      SELECT 1 FROM workload_intents ahead CROSS JOIN runners asking ON asking.id=ahead.workload_id
                       WHERE ahead.status='queued' AND ahead.pool_id=i.pool_id AND ahead.profile_id=i.profile_id
                         AND ahead.created_at<i.created_at AND asking.target_run_id IS NOT NULL
                         AND asking.status NOT IN ('deleted','failed')
                    ) THEN 0 ELSE 1 END,i.created_at,i.id
                ) AS turn,
                EXISTS (SELECT 1 FROM runners own WHERE own.id=i.workload_id AND own.target_run_id IS NOT NULL) AS for_a_run
          FROM workload_intents i
          WHERE i.status = 'queued'
            AND NOT EXISTS (SELECT 1 FROM workload_placements p WHERE p.intent_id=i.id)
            AND NOT ",
    runner_is_gone!(),
    "
          ORDER BY turn,i.created_at,i.id
          LIMIT ?2) waits
       ORDER BY rank,turn,created_at,id"
);

/// The intent [`evaluate`] settles, with its operation. Binds the intent.
pub(crate) const INTENT_TO_ADMIT: &str = concat!(
    "SELECT i.id,i.workload_id,i.generation,i.kind,i.pool_id,i.profile_id,i.target_id,
                i.agent_run_id,i.expected_profile_revision,i.status AS intent_status,
                o.status AS operation_status,i.reason_code AS intent_reason,
                o.reason_code AS operation_reason,",
    runner_is_gone!(),
    " AS runner_is_gone
           FROM workload_intents i JOIN fleet_operations o ON o.id=i.id
          WHERE i.id=?"
);

/// An intent for one run that found no room so far in a slice.
struct RunWaiting {
    pool: String,
    platform: String,
    made_at: i64,
    operation: String,
    asks: Asks,
}

/// What an intent of [`QUEUED_SCAN`] asks for, and in whose name: platform, its version,
/// target, kind, agent run and requester. If one finds no place, nor do the others.
type Asks = (
    String,
    Option<i64>,
    String,
    String,
    Option<String>,
    Option<String>,
);

fn asks(row: &sqlx::sqlite::SqliteRow) -> Asks {
    (
        row.get("profile_id"),
        row.get("expected_profile_revision"),
        row.get("target_id"),
        row.get("kind"),
        row.get("agent_run_id"),
        row.get("requested_by"),
    )
}

pub(crate) async fn run_slice(
    pool: &SqlitePool,
    controller: &Principal,
    limit: ScanLimit,
) -> Result<SliceReport, FleetError> {
    if !matches!(
        controller,
        Principal::Reconciler | Principal::Autoscaler | Principal::FixAgent
    ) {
        return Err(FleetError::Forbidden);
    }
    let now = crate::now_millis();
    // A platform that waited long for room comes first, and may have a machine held (#477).
    let mut room = RoomWaits::load(pool, now).await?;
    let admitted = room.serve_due(pool, controller).await?;
    let rows = sqlx::query(QUEUED_SCAN)
        .bind(now)
        .bind(
            i64::try_from(limit.get())
                .map_err(|_| FleetError::InvalidRequest("scan limit overflow"))?,
        )
        .fetch_all(pool)
        .await?;
    let mut report = SliceReport {
        scanned: rows.len(),
        admitted,
        queued: 0,
    };
    let mut runs_waiting = Vec::<RunWaiting>::new();
    for row in rows {
        if room.undecided() {
            report.admitted += room.serve_due(pool, controller).await?;
        }
        let operation_id: String = row.get("id");
        let (pool_id, profile_id): (String, String) = (row.get("pool_id"), row.get("profile_id"));
        let created_at: i64 = row.get("created_at");
        let for_a_run: bool = row.get("for_a_run");
        // Most intents in a slice wait for a machine that is not there, and
        // stay queued for the same reason pass after pass. Finding that out
        // takes no write: only an intent with something to write takes the
        // write lock (#395).
        match probe(pool, controller, &operation_id, &mut room).await? {
            Some(AdmissionOutcome::Queued) => {
                report.queued += 1;
                if for_a_run {
                    runs_waiting.push(RunWaiting {
                        pool: pool_id,
                        platform: profile_id,
                        made_at: created_at,
                        operation: operation_id,
                        asks: asks(&row),
                    });
                }
                continue;
            }
            Some(AdmissionOutcome::Noop) => continue,
            Some(AdmissionOutcome::Admitted) | None => {}
        }
        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
        let rank: i64 = row.get("rank");
        if rank > 0 {
            report.admitted +=
                serve_lower_ranks(&mut tx, controller, &operation_id, rank, &mut room).await?;
        }
        // Room may have come free since a run before this one found none, and it is
        // that run's: it is asked again under the same write lock, so this intent
        // gets only what the run can't use (#437). Only if this one would get a place:
        // most have a new reason to note, no more.
        let is_ahead = |run: &RunWaiting| {
            run.pool == pool_id && run.platform == profile_id && run.made_at < created_at
        };
        if runs_waiting.iter().any(is_ahead)
            && evaluate(&mut tx, controller, &operation_id, Pass::Probe, &mut room).await?
                == Some(AdmissionOutcome::Admitted)
        {
            let (ahead, mut still_waiting): (Vec<_>, Vec<_>) =
                runs_waiting.into_iter().partition(is_ahead);
            let mut without_a_place = std::collections::HashSet::new();
            for run in ahead {
                if without_a_place.contains(&run.asks) {
                    still_waiting.push(run);
                    continue;
                }
                match admit(&mut tx, controller, &run.operation, &mut room).await? {
                    AdmissionOutcome::Admitted => {
                        report.queued -= 1;
                        report.admitted += 1;
                    }
                    AdmissionOutcome::Noop => report.queued -= 1,
                    AdmissionOutcome::Queued => {
                        without_a_place.insert(run.asks.clone());
                        still_waiting.push(run);
                    }
                }
            }
            runs_waiting = still_waiting;
        }
        match admit(&mut tx, controller, &operation_id, &mut room).await? {
            AdmissionOutcome::Admitted => {
                tx.commit().await?;
                report.admitted += 1;
            }
            AdmissionOutcome::Queued => {
                tx.commit().await?;
                report.queued += 1;
                if for_a_run {
                    runs_waiting.push(RunWaiting {
                        pool: pool_id,
                        platform: profile_id,
                        made_at: created_at,
                        operation: operation_id,
                        asks: asks(&row),
                    });
                }
            }
            AdmissionOutcome::Noop => tx.commit().await?,
        }
    }
    Ok(report)
}

/// Before `intent`, of the given rank in [`QUEUED_SCAN`], takes a place, gives the intents of a
/// lower rank theirs: a turn that is due, then the pools that are first on shared machines.
/// Returns how many got one. They had their try earlier in the slice, but a place that came
/// free since would go to whichever intent is next (#461). Under the write lock of `intent`'s
/// own admission none can come free in between. When `intent` finds no place, nothing is tried.
async fn serve_lower_ranks(
    tx: &mut Transaction<'_, Sqlite>,
    controller: &Principal,
    intent: &str,
    rank: i64,
    room: &mut RoomWaits,
) -> Result<usize, FleetError> {
    if evaluate(tx, controller, intent, Pass::Probe, room).await?
        != Some(AdmissionOutcome::Admitted)
    {
        return Ok(0);
    }
    let waiting = sqlx::query(QUEUED_SCAN)
        .bind(crate::now_millis())
        .bind(-1_i64)
        .fetch_all(&mut **tx)
        .await?;
    let mut admitted = 0;
    let mut without_a_place = std::collections::HashSet::new();
    for row in waiting {
        if row.get::<i64, _>("rank") >= rank {
            break;
        }
        let asks = asks(&row);
        if without_a_place.contains(&asks) {
            continue;
        }
        match admit(tx, controller, row.get("id"), room).await? {
            AdmissionOutcome::Admitted => admitted += 1,
            AdmissionOutcome::Queued => {
                without_a_place.insert(asks);
            }
            AdmissionOutcome::Noop => {}
        }
    }
    Ok(admitted)
}

/// [`serve_lower_ranks`] outside a slice, with no machine held.
#[cfg(test)]
async fn serve_ahead(
    tx: &mut Transaction<'_, Sqlite>,
    controller: &Principal,
    intent: &str,
    rank: i64,
) -> Result<usize, FleetError> {
    let mut room = RoomWaits::none(crate::now_millis());
    serve_lower_ranks(tx, controller, intent, rank, &mut room).await
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AdmissionOutcome {
    Admitted,
    Queued,
    Noop,
}

/// How [`evaluate`] treats what it would write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pass {
    /// Inside a read transaction: write nothing. An intent that stays queued
    /// for the reason it already has is settled, and one that a machine could
    /// take now answers `Admitted`, though a [`Pass::Write`] may still withdraw
    /// it. Anything else answers `None`. Both need a [`Pass::Write`] under
    /// `BEGIN IMMEDIATE`.
    Probe,
    /// Inside `BEGIN IMMEDIATE`: write what the intent's outcome needs.
    Write,
}

/// What a write pass would do to `operation_id`, read in a deferred
/// transaction that takes no write lock and is rolled back (#395): `Some`
/// when nothing would be written, `None` when the intent needs a write pass.
/// Before #395 every queued intent took the write lock on every slice to
/// record the reason it already had, so a backlog no machine could take
/// (one machine offline for hours) held the lock for most of each pass and
/// starved every other writer into `busy_timeout`. A database that was busy
/// even for this read leaves the intent to the write pass, which waits for
/// the lock as before.
async fn probe(
    pool: &SqlitePool,
    controller: &Principal,
    operation_id: &str,
    room: &mut RoomWaits,
) -> Result<Option<AdmissionOutcome>, FleetError> {
    let mut tx = pool.begin().await?;
    let outcome = evaluate(&mut tx, controller, operation_id, Pass::Probe, room).await;
    tx.rollback().await?;
    match outcome {
        Ok(Some(AdmissionOutcome::Admitted)) => Ok(None),
        Ok(outcome) => Ok(outcome),
        Err(FleetError::Database(error)) if crate::db::sqlite_busy(&error) => Ok(None),
        Err(error) => Err(error),
    }
}

/// [`admit`] outside a slice, with no machine held.
#[cfg(test)]
pub(crate) async fn admit_operation(
    tx: &mut Transaction<'_, Sqlite>,
    controller: &Principal,
    operation_id: &str,
) -> Result<AdmissionOutcome, FleetError> {
    let mut room = RoomWaits::none(crate::now_millis());
    admit(tx, controller, operation_id, &mut room).await
}

/// Places `operation_id` or records why it waits, inside `BEGIN IMMEDIATE`.
async fn admit(
    tx: &mut Transaction<'_, Sqlite>,
    controller: &Principal,
    operation_id: &str,
    room: &mut RoomWaits,
) -> Result<AdmissionOutcome, FleetError> {
    evaluate(tx, controller, operation_id, Pass::Write, room)
        .await?
        .ok_or(FleetError::Invariant("a write pass settles every intent"))
}

async fn evaluate(
    tx: &mut Transaction<'_, Sqlite>,
    controller: &Principal,
    operation_id: &str,
    pass: Pass,
    room: &mut RoomWaits,
) -> Result<Option<AdmissionOutcome>, FleetError> {
    if !matches!(
        controller,
        Principal::Reconciler | Principal::Autoscaler | Principal::FixAgent
    ) {
        return Err(FleetError::Forbidden);
    }
    let Some(row) = sqlx::query(INTENT_TO_ADMIT)
        .bind(operation_id)
        .fetch_optional(&mut **tx)
        .await?
    else {
        return Err(FleetError::NotFound);
    };
    let intent_status: String = row.get("intent_status");
    let operation_status: String = row.get("operation_status");
    // Its runner may have gone since the scan (#295).
    if intent_status != "queued"
        || operation_status != "queued"
        || row.get::<bool, _>("runner_is_gone")
    {
        return Ok(Some(AdmissionOutcome::Noop));
    }
    let recorded = Recorded {
        intent: row.get("intent_reason"),
        operation: row.get("operation_reason"),
    };
    let intent = store::IntentRow {
        id: row.get("id"),
        workload_id: row.get("workload_id"),
        generation: row.get("generation"),
        kind: row.get("kind"),
        pool_id: row.get("pool_id"),
        profile_id: row.get("profile_id"),
        target_id: row.get("target_id"),
        agent_run_id: row.get("agent_run_id"),
        expected_profile_revision: row.get("expected_profile_revision"),
    };
    let now = crate::db::now_millis();
    if let Err(error) = service::recheck_intent_authorization(tx, controller, &intent).await {
        if is_durable_candidate_error(&error) {
            return reject(tx, pass, &recorded, &intent.id, reason_code(&error), now).await;
        }
        return Err(error);
    }
    match ensure_control_plane_ready(tx).await {
        Ok(()) => {}
        Err(FleetError::Queued(reason)) => {
            return reject(tx, pass, &recorded, &intent.id, reason, now).await;
        }
        Err(error) => return Err(error),
    }
    if let Some(reason) = pool_refusal(tx, &intent.pool_id).await? {
        return reject(tx, pass, &recorded, &intent.id, reason, now).await;
    }
    let (candidates, set_aside) = candidates(tx, &intent, now).await?;
    // When the only machines that could take it are failing their starts,
    // say so rather than "no eligible host".
    let mut last_reason = set_aside.then_some("machines_failing_starts");
    let mut waits_for_a_prepare = false;
    let mut kept_back = false;
    let mut refused_for_room = false;
    for candidate in candidates {
        if let Some(reason) = candidate_compatible(tx, &intent, &candidate).await? {
            last_reason = Some(reason);
            continue;
        }
        if !pool_has_capacity(tx, &intent, now).await? {
            last_reason = Some(if intent.kind == WorkloadKind::FixSandbox.as_str() {
                "physical_resource_exhausted"
            } else {
                "pool_capacity_exhausted"
            });
            continue;
        }
        if let Some(reason) = domains_fit(tx, &candidate).await? {
            room.consider(tx, &candidate).await?;
            refused_for_room = true;
            last_reason = Some(reason);
            continue;
        }
        if room.keeps_back(&intent, &candidate.host_id) {
            kept_back = true;
            continue;
        }
        if busy_preparing(tx, &candidate.host_id).await? {
            room.consider(tx, &candidate).await?;
            waits_for_a_prepare = true;
            continue;
        }
        if pass == Pass::Probe {
            return Ok(Some(AdmissionOutcome::Admitted));
        }
        let needed = run_needs_a_placed_runner(tx, &intent.workload_id).await?;
        if needed == Some(false) {
            service::withdraw_queued_in(
                tx,
                &intent.id,
                "run_needs_no_runner",
                "The workflow run this runner was for has a runner for each waiting job.",
            )
            .await?;
            return Ok(Some(AdmissionOutcome::Noop));
        }
        insert_admission(tx, &intent, &candidate, now).await?;
        room.placed(tx, &intent).await?;
        if needed.is_some() {
            withdraw_beside(tx, &intent.workload_id).await?;
        }
        return Ok(Some(AdmissionOutcome::Admitted));
    }
    if refused_for_room && !room.refused_for_room(tx, &intent, pass).await? {
        return Ok(None);
    }
    // A machine with room that only prepares too many runners takes it soon,
    // whatever stands in the way on the others. Next comes the machine that would
    // take it, were it not held for a larger request (#477).
    if waits_for_a_prepare {
        last_reason = Some("machines_busy_preparing");
    } else if kept_back {
        last_reason = Some(hold::HELD);
    }
    let reason = match last_reason {
        Some(reason) => reason,
        None => diagnose(tx, &intent, now).await?,
    };
    reject(tx, pass, &recorded, &intent.id, reason, now).await
}

/// Whether the workflow run of `runner` has a job left for one more placed runner;
/// `None` for a runner that is for any job. A job may have been cancelled since the
/// runner was asked for.
async fn run_needs_a_placed_runner(
    tx: &mut Transaction<'_, Sqlite>,
    runner: &str,
) -> Result<Option<bool>, FleetError> {
    Ok(
        sqlx::query_scalar(crate::per_run::RUN_NEEDS_A_PLACED_RUNNER)
            .bind(runner)
            .fetch_optional(&mut **tx)
            .await?,
    )
}

/// Withdraws the start requests that wait beside `runner`, just placed, for its
/// workflow run, once every job of the run has a placed runner. A run whose request
/// waits in one pool gets another in the pool that counts its job by now, and the
/// machine that has room first decides (#439). Until every job is served no request
/// is one too many: whichever goes might be the one a machine takes next.
async fn withdraw_beside(tx: &mut Transaction<'_, Sqlite>, runner: &str) -> Result<(), FleetError> {
    if run_needs_a_placed_runner(tx, runner).await? == Some(true) {
        return Ok(());
    }
    let beside: Vec<String> = sqlx::query_scalar(crate::per_run::REQUESTS_BESIDE)
        .bind(runner)
        .fetch_all(&mut **tx)
        .await?;
    for request in &beside {
        service::withdraw_queued_in(
            tx,
            request,
            "placed_elsewhere",
            "A machine took another runner for the workflow run's job first.",
        )
        .await?;
    }
    Ok(())
}

/// The reason an intent and its operation already carry.
struct Recorded {
    intent: Option<String>,
    operation: Option<String>,
}

/// Leaves the intent queued for `reason`. A probe settles it only when both
/// rows already say `reason`; a new reason waits for the write pass.
async fn reject(
    tx: &mut Transaction<'_, Sqlite>,
    pass: Pass,
    recorded: &Recorded,
    intent_id: &str,
    reason: &str,
    now: i64,
) -> Result<Option<AdmissionOutcome>, FleetError> {
    match pass {
        Pass::Probe
            if recorded.intent.as_deref() == Some(reason)
                && recorded.operation.as_deref() == Some(reason) =>
        {
            Ok(Some(AdmissionOutcome::Queued))
        }
        Pass::Probe => Ok(None),
        Pass::Write => {
            persist_rejection(tx, intent_id, reason, now).await?;
            Ok(Some(AdmissionOutcome::Queued))
        }
    }
}

/// Why the intent's pool takes no new runners, if it doesn't: an operator
/// paused it or all provisioning, it is being deleted, or it is shedding runners it no longer
/// needs. The passing states a reconcile pass sets (scaling, waiting,
/// updating, backoff, blocked) don't hold work back: the pass that raises a
/// pool to scaling is the one asking for this runner, and backoff and blocked
/// track failures on the built-in host, not on machines.
pub(super) async fn pool_refusal(
    tx: &mut Transaction<'_, Sqlite>,
    pool_id: &str,
) -> Result<Option<&'static str>, FleetError> {
    let Some(row) = sqlx::query(
        "SELECT paused,state,
                EXISTS (SELECT 1 FROM settings WHERE key='provisioningPaused' AND value='true')
                  AS provisioning_paused
           FROM runner_pools WHERE id=?",
    )
    .bind(pool_id)
    .fetch_optional(&mut **tx)
    .await?
    else {
        return Ok(None);
    };
    // Deleting comes first: marking a pool for deletion also sets `paused`,
    // and its queued work should say why it will never run (#402).
    Ok(if row.get::<String, _>("state") == "deleting" {
        Some("pool_deleting")
    } else if row.get::<bool, _>("paused") || row.get::<String, _>("state") == "paused" {
        Some("pool_paused")
    } else if row.get::<String, _>("state") == "draining" {
        Some("pool_draining")
    } else if row.get::<bool, _>("provisioning_paused") {
        Some("provisioning_paused")
    } else {
        None
    })
}

/// Names the first requirement no machine meets, so an operator can tell why
/// work is waiting: none approved and active, none online, every online one
/// holding an uncertain placement, none granted the repository, no backend of
/// the right kind, backend switched off, native trust missing, or every
/// candidate under pressure.
async fn diagnose(
    tx: &mut Transaction<'_, Sqlite>,
    intent: &store::IntentRow,
    now: i64,
) -> Result<&'static str, FleetError> {
    let Some(row) = sqlx::query(concat!(
        "WITH p AS (SELECT runtime_kind,execution_os,architecture FROM pool_execution_profiles WHERE id=?),
              active AS (SELECT * FROM fleet_hosts WHERE enrollment_state='approved' AND lifecycle_state='active'),
              online AS (SELECT * FROM active WHERE last_heartbeat_at>? AND authority_expires_at>?),
              settled AS (SELECT o.* FROM online o WHERE ",
        crate::fleet_host_takes_new_work!("o"),
        "),
              granted AS (SELECT o.* FROM settled o JOIN host_target_grants g ON g.host_id=o.id
                           WHERE g.target_id=? AND g.allow_schedule=1 AND g.revoked_at IS NULL),
              matching AS (SELECT b.*,h.pressure_state FROM granted h JOIN host_backends b ON b.host_id=h.id, p
                           WHERE b.runtime_kind=p.runtime_kind AND b.execution_os=p.execution_os
                             AND b.architecture=p.architecture)
         SELECT (SELECT COUNT(*) FROM active) AS active,
                (SELECT COUNT(*) FROM online) AS online,
                (SELECT COUNT(*) FROM settled) AS settled,
                (SELECT COUNT(*) FROM granted) AS granted,
                (SELECT COUNT(*) FROM matching) AS matching,
                (SELECT COUNT(*) FROM matching WHERE enabled=1 AND readiness='ready') AS enabled,
                (SELECT COUNT(*) FROM matching m WHERE m.enabled=1 AND m.pressure_state='normal') AS calm,
                (SELECT runtime_kind FROM p) AS runtime,
                (SELECT COUNT(*) FROM matching m JOIN host_target_grants g ON g.host_id=m.host_id
                  WHERE g.target_id=? AND g.allow_native=1 AND g.revoked_at IS NULL) AS native"
    ))
    .bind(&intent.profile_id)
    .bind(now - 45_000)
    .bind(now)
    .bind(&intent.target_id)
    .bind(&intent.target_id)
    .fetch_optional(&mut **tx)
    .await?
    else {
        return Ok("no_eligible_host");
    };
    let count = |name: &str| row.get::<i64, _>(name);
    Ok(if count("active") == 0 {
        "no_active_machine"
    } else if count("online") == 0 {
        "machines_offline"
    } else if count("settled") == 0 {
        // Online and holding work authority, so the cleanup that settles the
        // placement reaches them, but taking no new work until it does (#316).
        "uncertain_placements"
    } else if count("granted") == 0 {
        "target_not_granted"
    } else if count("matching") == 0 {
        "no_matching_backend"
    } else if count("enabled") == 0 {
        "backend_disabled"
    } else if row.get::<Option<String>, _>("runtime").as_deref() == Some("native_process")
        && count("native") == 0
    {
        "native_not_trusted"
    } else if count("calm") == 0 {
        "machines_under_pressure"
    } else {
        "no_eligible_host"
    })
}

fn is_durable_candidate_error(error: &FleetError) -> bool {
    matches!(
        error,
        FleetError::Forbidden
            | FleetError::NotFound
            | FleetError::StaleProfileRevision
            | FleetError::Queued(_)
            | FleetError::IdempotencyConflict
    )
}

fn reason_code(error: &FleetError) -> &'static str {
    match error {
        FleetError::Forbidden => "forbidden",
        FleetError::NotFound => "policy_unavailable",
        FleetError::StaleProfileRevision => "stale_profile_revision",
        FleetError::Queued(reason) => reason,
        FleetError::IdempotencyConflict => "duplicate_workload",
        _ => "no_eligible_host",
    }
}

async fn persist_rejection(
    tx: &mut Transaction<'_, Sqlite>,
    intent_id: &str,
    reason: &str,
    now: i64,
) -> Result<(), FleetError> {
    sqlx::query(
        "UPDATE workload_intents
            SET reason_code=?,updated_at=?
          WHERE id=? AND status='queued'
            AND EXISTS (SELECT 1 FROM fleet_operations
                         WHERE id=workload_intents.id AND status='queued')",
    )
    .bind(reason)
    .bind(now)
    .bind(intent_id)
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        "UPDATE fleet_operations
            SET reason_code=?,updated_at=?
          WHERE id=? AND status='queued'
            AND EXISTS (SELECT 1 FROM workload_intents
                         WHERE id=fleet_operations.id AND status='queued')",
    )
    .bind(reason)
    .bind(now)
    .bind(intent_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn ensure_control_plane_ready(tx: &mut Transaction<'_, Sqlite>) -> Result<(), FleetError> {
    let ready: Option<i64> = sqlx::query_scalar(
        "SELECT 1 FROM fleet_control_plane WHERE singleton=1 AND readiness='active'",
    )
    .fetch_optional(&mut **tx)
    .await?;
    if ready != Some(1) {
        return Err(FleetError::Queued("control_plane_not_ready"));
    }
    Ok(())
}

async fn candidate_compatible(
    tx: &mut Transaction<'_, Sqlite>,
    intent: &store::IntentRow,
    candidate: &Candidate,
) -> Result<Option<&'static str>, FleetError> {
    let target = target_from_db(tx, &intent.target_id).await?;
    let runtime = parse_runtime_kind(&candidate.runtime_kind)?;
    let execution_os = parse_execution_os(&candidate.execution_os)?;
    let architecture = parse_architecture(&candidate.architecture)?;
    let persistent = candidate.mode == "persistent";
    if candidate.mode != "ephemeral" && !persistent {
        return Ok(Some("unsupported_mode"));
    }
    if intent.kind == WorkloadKind::FixSandbox.as_str()
        && (!matches!(target, CiTarget::GithubRepository { .. })
            || runtime != RuntimeKind::Docker
            || execution_os != ExecutionOs::Linux)
    {
        return Ok(Some("unsupported_mode"));
    }
    let valid_labels = serde_json::from_str::<Vec<String>>(&candidate.labels_json)
        .map(|labels| {
            labels
                .into_iter()
                .all(|label| UpstreamText::new(label).is_ok())
        })
        .unwrap_or(false);
    let memory_mib = u64::try_from(candidate.memory_mib)
        .map_err(|_| FleetError::Invariant("invalid profile memory"))?;
    // A save refuses an in-memory `/tmp` that doesn't fit; a profile edited
    // behind it must not fail the slice when its command is sealed (#394).
    let valid_configuration = serde_json::from_str::<OperatorConfiguration>(&candidate.config_json)
        .is_ok_and(|profile| {
            !profile.in_memory_tmp || in_memory_tmp_fits(candidate.in_memory_tmp_mib, memory_mib)
        });
    if !valid_labels
        || !valid_configuration
        || candidate.image.is_empty()
        || candidate.image.chars().count() > 300
        || candidate.image.chars().any(char::is_control)
    {
        return Ok(Some("invalid_profile"));
    }
    let Ok(image) = ImageReference::try_from(candidate.image.clone()) else {
        return Ok(Some("invalid_profile"));
    };
    let resources = ResourceRequest::new(
        u32::try_from(candidate.cpu_millis)
            .map_err(|_| FleetError::Invariant("invalid profile CPU"))?,
        memory_mib,
        u64::try_from(candidate.disk_bytes)
            .map_err(|_| FleetError::Invariant("invalid profile disk"))?,
    )
    .map_err(|_| FleetError::Invariant("invalid profile resources"))?;
    let identity = BackendIdentity {
        host_id: parse_id::<HostId>(&candidate.host_id)?,
        backend_id: parse_id::<BackendId>(&candidate.backend_id)?,
        runtime_kind: runtime,
        execution_os,
        architecture,
    };
    let authority = CurrentAuthority {
        host_id: identity.host_id,
        host_epoch: HostEpoch::new(
            u64::try_from(candidate.host_epoch)
                .map_err(|_| FleetError::Invariant("invalid host epoch"))?,
        )
        .map_err(|_| FleetError::Invariant("invalid host epoch"))?,
        authority_session_id: candidate
            .authority_session_id
            .parse::<AuthoritySessionId>()
            .map_err(|_| FleetError::Invariant("invalid authority session ID"))?,
        boot_id: UpstreamText::new(candidate.boot_id.clone())
            .map_err(|_| FleetError::Invariant("invalid boot identity"))?,
        control_plane_incarnation: candidate
            .control_plane_incarnation
            .parse::<ControlPlaneIncarnation>()
            .map_err(|_| FleetError::Invariant("invalid control-plane incarnation"))?,
    };
    let probe = match (
        candidate.probe_received_at,
        candidate.probe_epoch,
        candidate.probe_session_id.as_deref(),
        candidate.probe_boot_id.as_deref(),
        candidate.probe_incarnation.as_deref(),
    ) {
        (Some(received_at), Some(epoch), Some(session), Some(boot), Some(incarnation)) => {
            Some(CurrentProbe {
                host_id: identity.host_id,
                backend_id: identity.backend_id,
                received_at: WireTimestamp::from_millis(received_at)
                    .map_err(|_| FleetError::Invariant("invalid probe receipt timestamp"))?,
                host_epoch: HostEpoch::new(
                    u64::try_from(epoch)
                        .map_err(|_| FleetError::Invariant("invalid probe epoch"))?,
                )
                .map_err(|_| FleetError::Invariant("invalid probe epoch"))?,
                authority_session_id: session
                    .parse::<AuthoritySessionId>()
                    .map_err(|_| FleetError::Invariant("invalid probe session ID"))?,
                boot_id: UpstreamText::new(boot.to_owned())
                    .map_err(|_| FleetError::Invariant("invalid probe boot identity"))?,
                control_plane_incarnation: incarnation
                    .parse::<ControlPlaneIncarnation>()
                    .map_err(|_| FleetError::Invariant("invalid probe incarnation"))?,
            })
        }
        _ => None,
    };
    let requirement = ExecutionRequirement {
        runtime_kind: runtime,
        execution_os,
        architecture,
        runner: SupportedRunner {
            target_kind: TargetKind::from(&target),
            mode: if persistent {
                RunnerMode::Persistent
            } else {
                RunnerMode::Ephemeral
            },
        },
        environment: image,
        resources,
        requires_interactive: candidate.requires_interactive,
        requires_docker_socket: candidate.requires_docker_socket,
    };
    let Ok(capabilities) = BackendCapabilities::parse(candidate.capabilities_json.as_bytes())
    else {
        return Ok(Some("capability_unverified"));
    };
    match capabilities.evaluate(
        &identity,
        &requirement,
        probe.as_ref(),
        &authority,
        WireTimestamp::from_millis(crate::db::now_millis())
            .map_err(|_| FleetError::Invariant("invalid admission timestamp"))?,
    ) {
        Ok(_) => Ok(None),
        Err(error) => Ok(Some(error.reason_code())),
    }
}

/// Machines that could take `intent`, in the order to try them, and whether
/// any was left out because it keeps failing starts (see
/// [`super::start_health`]). Machines this runner's earlier attempts failed on
/// come last, so a retry lands there only when no other machine can take it.
async fn candidates(
    tx: &mut Transaction<'_, Sqlite>,
    intent: &store::IntentRow,
    now: i64,
) -> Result<(Vec<Candidate>, bool), FleetError> {
    let rows = sqlx::query(
        concat!(
        "SELECT h.id AS host_id,b.id AS backend_id,b.domain_id,h.epoch,
                h.agent_session_id,h.boot_id,h.authority_incarnation,h.authority_expires_at,
                p.revision AS profile_revision,p.cpu_millis,p.memory_mib,p.disk_bytes,
                p.runtime_kind,p.execution_os,p.architecture,p.mode,p.requires_interactive,
                p.requires_docker_socket,p.labels_json,p.config_json,p.image,
                (SELECT pool.in_memory_tmp_mib FROM runner_pools pool WHERE pool.id=p.pool_id)
                  AS in_memory_tmp_mib,
                b.capabilities_json,b.last_probed_at,b.probe_epoch,b.probe_session_id,
                b.probe_boot_id,b.probe_incarnation,
                (SELECT COUNT(DISTINCT other.runtime_kind||'/'||other.execution_os||'/'||other.architecture)
                   FROM pool_execution_profiles other
                   JOIN host_backends served ON served.host_id=h.id AND served.enabled=1
                                            AND served.runtime_kind=other.runtime_kind
                                            AND served.execution_os=other.execution_os
                                            AND served.architecture=other.architecture
                  WHERE other.enabled=1 AND other.archived_at IS NULL
                    AND NOT (other.runtime_kind=p.runtime_kind AND other.execution_os=p.execution_os
                             AND other.architecture=p.architecture)) AS other_platforms,
                (SELECT d.cpu_millis FROM host_resource_domains d WHERE d.id=b.domain_id AND d.host_id=h.id)
                  - COALESCE((SELECT SUM(a.cpu_millis) FROM capacity_allocations a
                               WHERE a.domain_id=b.domain_id AND a.host_id=h.id AND a.state != 'released'), 0)
                  AS free_cpu_millis
           FROM workload_intents i
           JOIN fleet_operations o ON o.id=i.id
           JOIN pool_execution_profiles p ON p.id=i.profile_id AND p.pool_id=i.pool_id
           JOIN host_backends b ON b.runtime_kind=p.runtime_kind
                                AND b.execution_os=p.execution_os
                                AND b.architecture=p.architecture
           JOIN fleet_hosts h ON h.id=b.host_id
           JOIN fleet_control_plane cp ON cp.singleton=1
                                      AND cp.readiness='active'
                                      AND cp.incarnation=h.authority_incarnation
           JOIN host_target_grants g ON g.host_id=h.id AND g.target_id=i.target_id
          WHERE i.id=? AND i.status='queued' AND o.status='queued'
            AND NOT EXISTS (SELECT 1 FROM workload_placements existing WHERE existing.intent_id=i.id)
            AND p.enabled=1 AND p.revision=i.expected_profile_revision
            AND (i.kind != 'fix_sandbox' OR (
              p.runtime_kind='docker' AND p.execution_os='linux'
              AND EXISTS (
                SELECT 1 FROM fleet_ci_targets t JOIN agent_runs ar
                  ON ar.repository_id=t.repository_id
                 WHERE t.id=i.target_id AND t.kind='github_repository'
                   AND ar.id=i.agent_run_id AND ar.status IN ('queued','running')
                   AND ar.cancel_requested=0
                   AND (o.principal_kind != 'user' OR ar.requested_by=o.requested_by_user_id)
              )
            ))
            AND (i.kind != 'fix_sandbox' OR NOT EXISTS (
              SELECT 1 FROM workload_intents duplicate
               WHERE duplicate.agent_run_id=i.agent_run_id AND duplicate.id != i.id
                 AND duplicate.status IN ('queued','admitted')
            ))
            AND EXISTS (SELECT 1 FROM profile_ci_targets pct
                         WHERE pct.profile_id=i.profile_id AND pct.target_id=i.target_id
                           AND pct.enabled=1 AND pct.revoked_at IS NULL)
            AND b.enabled=1 AND b.readiness='ready'
            AND g.allow_schedule=1 AND g.revoked_at IS NULL
            AND (p.requires_interactive=0 OR g.allow_interactive=1)
            AND (o.principal_kind != 'user' OR EXISTS (
              SELECT 1 FROM host_user_grants hug
               WHERE hug.host_id=h.id AND hug.user_id=o.requested_by_user_id
                 AND hug.permission IN ('operator','admin') AND hug.revoked_at IS NULL
            ))
            AND h.enrollment_state='approved' AND h.lifecycle_state='active'
            AND h.integrity_state='verified' AND h.pressure_state='normal'
            AND h.last_heartbeat_at IS NOT NULL AND h.last_heartbeat_at > ?
            AND h.last_heartbeat_at <= ?
            AND h.last_inventory_at IS NOT NULL AND h.last_inventory_at > ?
            AND h.last_inventory_at <= ?
            AND h.authority_expires_at IS NOT NULL AND h.authority_expires_at > ?
            AND h.authority_expires_at <= ?
            AND h.inventory_complete=1
            AND h.authority_incarnation IS NOT NULL
            AND h.agent_session_id IS NOT NULL AND h.boot_id IS NOT NULL
            AND h.inventory_epoch=h.epoch
            AND h.inventory_session_id=h.agent_session_id
            AND h.inventory_boot_id=h.boot_id
            AND NOT EXISTS (
              SELECT 1 FROM fleet_ci_targets t JOIN installations ins
                ON ins.id=t.installation_id
               WHERE t.id=i.target_id AND ins.suspended_at IS NOT NULL
            )
            AND NOT EXISTS (
              SELECT 1 FROM runner_pool_installations rpi
               JOIN installations pins ON pins.id=rpi.installation_id
              WHERE rpi.pool_id=i.pool_id AND pins.suspended_at IS NOT NULL
            )
            AND (
              o.principal_kind != 'user' OR NOT EXISTS (
                SELECT 1 FROM (
                  SELECT installation_id FROM runner_pool_installations WHERE pool_id=i.pool_id
                  UNION
                  SELECT installation_id FROM runner_pools WHERE id=i.pool_id
                ) required
                WHERE NOT EXISTS (
                  SELECT 1 FROM user_installations ui JOIN users u ON u.id=ui.user_id
                   WHERE ui.user_id=o.requested_by_user_id
                     AND ui.installation_id=required.installation_id
                     AND (ui.permission='admin' OR u.role='admin')
                )
              )
            )
            AND (
              o.principal_kind != 'user' OR NOT EXISTS (
                SELECT 1 FROM runner_pool_bitbucket_connections rpc
                WHERE rpc.pool_id=i.pool_id AND NOT EXISTS (
                  SELECT 1 FROM bitbucket_user_grants bug JOIN users u ON u.id=bug.user_id
                   WHERE bug.user_id=o.requested_by_user_id
                     AND bug.connection_id=rpc.connection_id
                     AND bug.revoked_at IS NULL
                     AND (bug.permission='admin' OR u.role='admin')
                )
              )
            )
            AND (
              o.principal_kind != 'user' OR EXISTS (
                SELECT 1 FROM fleet_ci_targets t
                 WHERE t.id=i.target_id AND (
                   (t.installation_id IS NOT NULL AND EXISTS (
                     SELECT 1 FROM user_installations ui JOIN users u ON u.id=ui.user_id
                      WHERE ui.user_id=o.requested_by_user_id
                        AND ui.installation_id=t.installation_id
                        AND (ui.permission='admin' OR u.role='admin')
                   )) OR
                   (t.bitbucket_connection_id IS NOT NULL AND EXISTS (
                     SELECT 1 FROM bitbucket_user_grants bug JOIN users u ON u.id=bug.user_id
                      WHERE bug.user_id=o.requested_by_user_id
                        AND bug.connection_id=t.bitbucket_connection_id
                        AND bug.revoked_at IS NULL
                        AND (bug.permission='admin' OR u.role='admin')
                   ))
                 )
              )
            )
            AND (p.runtime_kind != 'native_process' OR g.allow_native=1)
            AND (p.requires_docker_socket=0 OR g.allow_docker_socket=1)
            AND ",
        // No new work while a placement on the machine is uncertain (#316).
        crate::fleet_host_takes_new_work!("h"),
        "
          -- A machine other platforms also run on goes last, so it stays free
          -- for work that may have nowhere else to go; then the roomiest.
          ORDER BY other_platforms,free_cpu_millis DESC,h.id,b.id"
    ))
    .bind(&intent.id)
    .bind(now.saturating_sub(45_000))
    .bind(now)
    .bind(now.saturating_sub(45_000))
    .bind(now)
    .bind(now)
    .bind(now.saturating_add(90_000))
    .fetch_all(&mut **tx)
    .await?;
    let mut result = Vec::with_capacity(rows.len());
    let mut gates = std::collections::HashMap::<String, bool>::new();
    let mut set_aside = false;
    for row in rows {
        let host_id: String = row.get("host_id");
        let gated = if let Some(gated) = gates.get(&host_id) {
            *gated
        } else {
            let gated = super::start_health::start_gate(tx, &host_id, now)
                .await?
                .is_some();
            gates.insert(host_id, gated);
            gated
        };
        if gated {
            set_aside = true;
            continue;
        }
        let candidate = Candidate {
            host_id: row.get("host_id"),
            backend_id: row.get("backend_id"),
            domain_id: row.get("domain_id"),
            host_epoch: row.get("epoch"),
            authority_session_id: row.get("agent_session_id"),
            boot_id: row.get("boot_id"),
            control_plane_incarnation: row.get("authority_incarnation"),
            session_id: None,
            profile_revision: row.get("profile_revision"),
            cpu_millis: row.get("cpu_millis"),
            memory_mib: row.get("memory_mib"),
            disk_bytes: row.get("disk_bytes"),
            runtime_kind: row.get("runtime_kind"),
            execution_os: row.get("execution_os"),
            architecture: row.get("architecture"),
            mode: row.get("mode"),
            requires_interactive: row.get::<i64, _>("requires_interactive") != 0,
            requires_docker_socket: row.get::<i64, _>("requires_docker_socket") != 0,
            labels_json: row.get("labels_json"),
            config_json: row.get("config_json"),
            in_memory_tmp_mib: super::targets::in_memory_tmp_mib(row.get("in_memory_tmp_mib")),
            image: row.get("image"),
            capabilities_json: row.get("capabilities_json"),
            probe_received_at: row.get("last_probed_at"),
            probe_epoch: row.get("probe_epoch"),
            probe_session_id: row.get("probe_session_id"),
            probe_boot_id: row.get("probe_boot_id"),
            probe_incarnation: row.get("probe_incarnation"),
        };
        let candidate = if candidate.requires_interactive {
            let Some(session_id) = available_session(tx, intent, &candidate.host_id, now).await?
            else {
                continue;
            };
            Candidate {
                session_id: Some(session_id),
                ..candidate
            }
        } else {
            candidate
        };
        if !host_selector_matches(tx, intent, &candidate.host_id).await? {
            continue;
        }
        result.push(candidate);
    }
    let avoided: Vec<String> = sqlx::query_scalar::<_, String>(
        "SELECT avoid_host_ids_json FROM workload_intents WHERE id=?",
    )
    .bind(&intent.id)
    .fetch_optional(&mut **tx)
    .await?
    .and_then(|json| serde_json::from_str(&json).ok())
    .unwrap_or_default();
    // A stable sort keeps the query's order within each group.
    result.sort_by_key(|candidate| avoided.contains(&candidate.host_id));
    Ok((result, set_aside))
}

async fn available_session(
    tx: &mut Transaction<'_, Sqlite>,
    intent: &store::IntentRow,
    host_id: &str,
    now: i64,
) -> Result<Option<String>, FleetError> {
    let row = sqlx::query(
        "SELECT s.id
           FROM host_sessions s
           JOIN host_session_target_grants st ON st.session_id=s.id AND st.target_id=?
          WHERE s.host_id=? AND s.helper_state='ready' AND s.authorized=1
            AND st.revoked_at IS NULL
            AND s.last_seen_at IS NOT NULL AND s.last_seen_at > ? AND s.last_seen_at <= ?
            AND (SELECT COUNT(*) FROM workload_placements p
                  WHERE p.session_id=s.id
                    AND NOT (
                      p.local_absence_proven_at IS NOT NULL
                      AND p.delayed_starts_excluded_at IS NOT NULL
                      AND NOT EXISTS (
                        SELECT 1 FROM capacity_allocations a
                         WHERE a.placement_id=p.id AND a.state != 'released'
                      )
                    )) < s.max_jobs
          ORDER BY s.id LIMIT 1",
    )
    .bind(&intent.target_id)
    .bind(host_id)
    .bind(now.saturating_sub(45_000))
    .bind(now)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row.map(|row| row.get("id")))
}

async fn host_selector_matches(
    tx: &mut Transaction<'_, Sqlite>,
    intent: &store::IntentRow,
    host_id: &str,
) -> Result<bool, FleetError> {
    let host_selectors: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM profile_host_selectors WHERE profile_id=? AND kind='host'",
    )
    .bind(&intent.profile_id)
    .fetch_one(&mut **tx)
    .await?;
    let tag_selectors: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM profile_host_selectors WHERE profile_id=? AND kind='tag'",
    )
    .bind(&intent.profile_id)
    .fetch_one(&mut **tx)
    .await?;
    if host_selectors == 0 && tag_selectors == 0 {
        let all_hosts: i64 = sqlx::query_scalar(
            "SELECT all_authorized_hosts FROM pool_execution_profiles WHERE id=? AND pool_id=?",
        )
        .bind(&intent.profile_id)
        .bind(&intent.pool_id)
        .fetch_one(&mut **tx)
        .await?;
        return Ok(all_hosts != 0);
    }
    if host_selectors != 0 {
        let host_match: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM profile_host_selectors
              WHERE profile_id=? AND kind='host' AND host_id=?",
        )
        .bind(&intent.profile_id)
        .bind(host_id)
        .fetch_one(&mut **tx)
        .await?;
        if host_match == 0 {
            return Ok(false);
        }
    }
    let tags = sqlx::query(
        "SELECT tag_key,tag_value FROM profile_host_selectors
          WHERE profile_id=? AND kind='tag'",
    )
    .bind(&intent.profile_id)
    .fetch_all(&mut **tx)
    .await?;
    let Some(host_tags): Option<String> =
        sqlx::query_scalar("SELECT tags_json FROM fleet_hosts WHERE id=?")
            .bind(host_id)
            .fetch_optional(&mut **tx)
            .await?
    else {
        return Ok(false);
    };
    let host_tags: serde_json::Value = serde_json::from_str(&host_tags)
        .map_err(|_| FleetError::Invariant("host tags are not valid JSON"))?;
    let matching_tags = tags.iter().filter(|row| {
        let key: String = row.get("tag_key");
        let value: String = row.get("tag_value");
        host_tags.get(&key).and_then(serde_json::Value::as_str) == Some(value.as_str())
    });
    Ok(matching_tags.count() == usize::try_from(tag_selectors).unwrap_or(usize::MAX))
}

/// The placements a pool's CI runners still hold: those not yet proven gone and excluded from
/// delayed starts, and those proven so but still holding an allocation. It runs once per
/// candidate machine inside admission's write transaction, so it must not walk the pool's
/// history: a busy pool keeps tens of thousands of intents, and walking them (first as a scan,
/// then through `workload_intents_pool_kind_idx`) held the write lock long enough to time out the
/// API's writes (503) on a busy hour. It walks the two partial indexes of migration 0059 instead,
/// which hold only the unsettled placements and the held allocations, and looks each intent up by
/// its key. `CROSS JOIN` fixes that order and `INDEXED BY` the indexes, since production keeps
/// no planner statistics. The two parts are disjoint.
pub(crate) const MANAGED_RUNNER_COUNT: &str = "SELECT
      (SELECT COUNT(*)
         FROM workload_placements p INDEXED BY workload_placements_unsettled_idx
        CROSS JOIN workload_intents i ON i.id=p.intent_id
        WHERE (p.local_absence_proven_at IS NULL OR p.delayed_starts_excluded_at IS NULL)
          AND i.pool_id=?1 AND i.kind='ci_runner')
    + (SELECT COUNT(*)
         FROM workload_placements p
        CROSS JOIN workload_intents i ON i.id=p.intent_id
        WHERE p.id IN (SELECT a.placement_id
                         FROM capacity_allocations a INDEXED BY capacity_allocations_held_idx
                        WHERE a.state != 'released')
          AND p.local_absence_proven_at IS NOT NULL
          AND p.delayed_starts_excluded_at IS NOT NULL
          AND i.pool_id=?1 AND i.kind='ci_runner')";

/// The pool's runners that never went through fleet admission: no placement and
/// no intent. Binds the pool.
const UNPLACED_RUNNER_COUNT: &str =
    "SELECT COUNT(*) FROM runners r WHERE r.pool_id=? AND r.deleted_at IS NULL
          AND NOT EXISTS (SELECT 1 FROM workload_placements p WHERE p.runner_id=r.id)
          AND NOT EXISTS (SELECT 1 FROM workload_intents i WHERE i.workload_id=r.id)";

async fn pool_has_capacity(
    tx: &mut Transaction<'_, Sqlite>,
    intent: &store::IntentRow,
    _now: i64,
) -> Result<bool, FleetError> {
    if intent.kind != WorkloadKind::CiRunner.as_str() {
        return Ok(true);
    }
    let Some((max_count,)): Option<(i64,)> =
        sqlx::query_as("SELECT max_count FROM runner_pools WHERE id=?")
            .bind(&intent.pool_id)
            .fetch_optional(&mut **tx)
            .await?
    else {
        return Err(FleetError::NotFound);
    };
    Ok(pool_runner_count(tx, &intent.pool_id).await? < max_count)
}

/// The pool's runners that count against its maximum.
pub(super) async fn pool_runner_count(
    connection: &mut sqlx::SqliteConnection,
    pool_id: &str,
) -> Result<i64, FleetError> {
    let legacy: i64 = sqlx::query_scalar(UNPLACED_RUNNER_COUNT)
        .bind(pool_id)
        .fetch_one(&mut *connection)
        .await?;
    let managed: i64 = sqlx::query_scalar(MANAGED_RUNNER_COUNT)
        .bind(pool_id)
        .fetch_one(connection)
        .await?;
    legacy
        .checked_add(managed)
        .ok_or(FleetError::Invariant("pool count overflow"))
}

/// Whether the machine already holds as many runners prepared but not yet
/// started as it may ([`DEFAULT_MAX_PENDING_PREPARES`], or its own cap). The
/// runner then waits, queued, until one of them has its start issued. Read
/// on `workload_placements_host_idx(host_id,state)`.
async fn busy_preparing(
    tx: &mut Transaction<'_, Sqlite>,
    host_id: &str,
) -> Result<bool, FleetError> {
    Ok(sqlx::query_scalar(
        "SELECT (SELECT COUNT(*) FROM workload_placements
                  WHERE host_id=?1 AND state IN ('preparing','registering'))
                >= COALESCE((SELECT max_pending_prepares FROM fleet_hosts WHERE id=?1),?2)",
    )
    .bind(host_id)
    .bind(DEFAULT_MAX_PENDING_PREPARES)
    .fetch_one(&mut **tx)
    .await?)
}

/// What a runner of the candidate's platform needs.
fn requested(candidate: &Candidate) -> Result<ResourceAmount, FleetError> {
    ResourceAmount::new(
        u64::try_from(candidate.cpu_millis).map_err(|_| FleetError::Invariant("negative CPU"))?,
        u64::try_from(candidate.memory_mib)
            .map_err(|_| FleetError::Invariant("negative memory"))?,
        u64::try_from(candidate.disk_bytes).map_err(|_| FleetError::Invariant("negative disk"))?,
    )
    .map_err(|_| FleetError::Invariant("profile resource exceeds integer bounds"))
}

fn budget(domain: &DomainRow) -> Result<ResourceAmount, FleetError> {
    let amount =
        |value: i64| u64::try_from(value).map_err(|_| FleetError::Invariant("negative budget"));
    ResourceAmount::new(
        amount(domain.cpu_millis)?,
        amount(domain.memory_mib)?,
        amount(domain.disk_bytes)?,
    )
    .map_err(|_| FleetError::Invariant("budget exceeds integer bounds"))
}

/// What is allocated of a resource domain. Binds the domain and its machine.
const ALLOCATIONS: &str = "SELECT cpu_millis,memory_mib,disk_bytes FROM capacity_allocations
      WHERE domain_id=? AND host_id=? AND state != 'released'";

/// The sum of the allocations of `domain` that `allocations` selects.
async fn allocated(
    tx: &mut Transaction<'_, Sqlite>,
    allocations: &'static str,
    domain: &DomainRow,
    host_id: &str,
) -> Result<ResourceAmount, FleetError> {
    let rows = sqlx::query(allocations)
        .bind(&domain.id)
        .bind(host_id)
        .fetch_all(&mut **tx)
        .await?;
    let amount = |row: &sqlx::sqlite::SqliteRow, axis: &str| {
        u64::try_from(row.get::<i64, _>(axis))
            .map_err(|_| FleetError::Invariant("negative allocation"))
    };
    let mut aggregate = ResourceAmount::ZERO;
    for row in rows {
        let one = ResourceAmount::new(
            amount(&row, "cpu_millis")?,
            amount(&row, "memory_mib")?,
            amount(&row, "disk_bytes")?,
        )
        .map_err(|_| FleetError::Invariant("allocation exceeds integer bounds"))?;
        aggregate = aggregate
            .checked_add(one)
            .map_err(|_| FleetError::Invariant("allocation aggregate overflow"))?;
    }
    Ok(aggregate)
}

async fn domains_fit(
    tx: &mut Transaction<'_, Sqlite>,
    candidate: &Candidate,
) -> Result<Option<&'static str>, FleetError> {
    let path = domain_path(tx, &candidate.domain_id, &candidate.host_id).await?;
    let request = requested(candidate)?;
    for domain in path {
        let aggregate = allocated(tx, ALLOCATIONS, &domain, &candidate.host_id).await?;
        let capacity = budget(&domain)?;
        let Ok(remaining) = capacity.checked_sub(aggregate) else {
            return Ok(Some(if domain.parent_domain_id.is_none() {
                "physical_resource_exhausted"
            } else {
                "child_resource_exhausted"
            }));
        };
        if !remaining.fits_request(request) {
            return Ok(Some(if domain.parent_domain_id.is_none() {
                "physical_resource_exhausted"
            } else {
                "child_resource_exhausted"
            }));
        }
    }
    Ok(None)
}

async fn domain_path(
    tx: &mut Transaction<'_, Sqlite>,
    leaf: &str,
    host_id: &str,
) -> Result<Vec<DomainRow>, FleetError> {
    let mut result = Vec::new();
    let mut current = Some(leaf.to_owned());
    let mut seen = HashSet::new();
    while let Some(id) = current.take() {
        if !seen.insert(id.clone())
            || result.len() >= super::protocol::primitives::MAX_RESOURCE_DOMAIN_DEPTH
        {
            return Err(FleetError::Invariant(
                "resource domain topology is cyclic or too deep",
            ));
        }
        let Some(row) = sqlx::query(
            "SELECT id,parent_domain_id,host_id,cpu_millis,memory_mib,disk_bytes,revision
               FROM host_resource_domains WHERE id=? AND host_id=?",
        )
        .bind(&id)
        .bind(host_id)
        .fetch_optional(&mut **tx)
        .await?
        else {
            return Err(FleetError::Invariant(
                "resource domain is missing or cross-host",
            ));
        };
        let parent: Option<String> = row.get("parent_domain_id");
        result.push(DomainRow {
            id: row.get("id"),
            parent_domain_id: parent.clone(),
            cpu_millis: row.get("cpu_millis"),
            memory_mib: row.get("memory_mib"),
            disk_bytes: row.get("disk_bytes"),
            revision: row.get("revision"),
        });
        current = parent;
    }
    Ok(result)
}

async fn insert_admission(
    tx: &mut Transaction<'_, Sqlite>,
    intent: &store::IntentRow,
    candidate: &Candidate,
    now: i64,
) -> Result<(), FleetError> {
    let placement_id = new_id::<PlacementId>()?;
    let command_id = Uuid::new_v4();
    let generation = intent.generation;
    let epoch = candidate.host_epoch;
    let configuration = effective_configuration(candidate)?;
    let snapshot = json!({
        "runtime_kind": candidate.runtime_kind,
        "execution_os": candidate.execution_os,
        "architecture": candidate.architecture,
        "mode": candidate.mode,
        "requires_interactive": candidate.requires_interactive,
        "requires_docker_socket": candidate.requires_docker_socket,
        "labels": serde_json::from_str::<serde_json::Value>(&candidate.labels_json)
            .map_err(|_| FleetError::Invariant("invalid profile labels"))?,
        "config": serde_json::to_value(&configuration)
            .map_err(|_| FleetError::Invariant("invalid effective configuration"))?,
        "image": candidate.image,
        "cpu_millis": candidate.cpu_millis,
        "memory_mib": candidate.memory_mib,
        "disk_bytes": candidate.disk_bytes,
        "profile_revision": candidate.profile_revision,
    });
    sqlx::query(
        "INSERT INTO workload_placements
         (id,intent_id,workload_id,generation,host_id,backend_id,host_epoch,session_id,
          profile_revision,target_id,config_snapshot_json,cpu_millis,memory_mib,disk_bytes,
          state,agent_run_id,created_at,updated_at)
         VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?, 'preparing',?,?,?)",
    )
    .bind(placement_id.to_string())
    .bind(&intent.id)
    .bind(&intent.workload_id)
    .bind(generation)
    .bind(&candidate.host_id)
    .bind(&candidate.backend_id)
    .bind(epoch)
    .bind(candidate.session_id.as_deref())
    .bind(candidate.profile_revision)
    .bind(&intent.target_id)
    .bind(snapshot.to_string())
    .bind(candidate.cpu_millis)
    .bind(candidate.memory_mib)
    .bind(candidate.disk_bytes)
    .bind(intent.agent_run_id.as_deref())
    .bind(now)
    .bind(now)
    .execute(&mut **tx)
    .await?;

    let path = domain_path(tx, &candidate.domain_id, &candidate.host_id).await?;
    let mut allocation_ids = Vec::with_capacity(path.len());
    for domain in path {
        let allocation_id = new_id::<AllocationId>()?;
        allocation_ids.push(allocation_id.to_string());
        sqlx::query(
            "INSERT INTO capacity_allocations
             (id,placement_id,host_id,backend_id,host_epoch,domain_id,policy_revision,
              cpu_millis,memory_mib,disk_bytes,created_at,updated_at)
             VALUES (?,?,?,?,?,?,?,?,?,?,?,?)",
        )
        .bind(allocation_id.to_string())
        .bind(placement_id.to_string())
        .bind(&candidate.host_id)
        .bind(&candidate.backend_id)
        .bind(epoch)
        .bind(domain.id)
        .bind(domain.revision)
        .bind(candidate.cpu_millis)
        .bind(candidate.memory_mib)
        .bind(candidate.disk_bytes)
        .bind(now)
        .bind(now)
        .execute(&mut **tx)
        .await?;
    }

    let operation_id = &intent.id;
    let deadline = now
        .checked_add(1_200_000)
        .ok_or(FleetError::Invariant("prepare deadline overflow"))?;
    let envelope = build_prepare_envelope(
        tx,
        intent,
        candidate,
        placement_id,
        command_id,
        generation,
        &allocation_ids,
        now,
        deadline,
    )
    .await?;
    let envelope = envelope
        .seal_hash()
        .map_err(|_| FleetError::Invariant("invalid prepare command envelope"))?;
    let command_hash = envelope.request_hash.clone();
    let command_payload_text = serde_json::to_string(&envelope)
        .map_err(|_| FleetError::Invariant("prepare command serialization failed"))?;
    sqlx::query(
        "INSERT INTO host_commands
         (id,operation_id,scope,placement_id,host_id,backend_id,host_epoch,generation,kind,
          protocol_version,request_hash,payload_json,expected_revision,issued_at,deadline_at,idempotency_key)
         VALUES (?,?,?,?,?,?,?,?,'prepare_environment',1,?,?,?,?,?,?)",
    )
    .bind(command_id.to_string())
    .bind(operation_id)
    .bind("placement")
    .bind(placement_id.to_string())
    .bind(&candidate.host_id)
    .bind(&candidate.backend_id)
    .bind(epoch)
    .bind(generation)
    .bind(&command_hash)
    .bind(command_payload_text)
    .bind(candidate.profile_revision)
    .bind(now)
    .bind(deadline)
    .bind(format!("prepare:{placement_id}"))
    .execute(&mut **tx)
    .await?;

    sqlx::query(
        "UPDATE workload_intents SET status='admitted',reason_code=NULL,updated_at=? WHERE id=?",
    )
    .bind(now)
    .bind(&intent.id)
    .execute(&mut **tx)
    .await?;
    // Admission only queues the prepare command; delivery determines completion.
    sqlx::query(
        "UPDATE fleet_operations
            SET status='running',reason_code=NULL,updated_at=?
          WHERE id=? AND status='queued'",
    )
    .bind(now)
    .bind(operation_id)
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        "INSERT INTO fleet_events (id,host_id,placement_id,target_id,kind,detail_json,created_at)
         VALUES (?,?,?,?,?,?,?)",
    )
    .bind(command_id.to_string())
    .bind(&candidate.host_id)
    .bind(placement_id.to_string())
    .bind(&intent.target_id)
    .bind("placement_admitted")
    .bind(json!({"state":"preparing", "runtime_kind": candidate.runtime_kind}).to_string())
    .bind(now)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn build_prepare_envelope(
    tx: &mut Transaction<'_, Sqlite>,
    intent: &store::IntentRow,
    candidate: &Candidate,
    placement_id: PlacementId,
    command_id: Uuid,
    generation: i64,
    allocation_ids: &[String],
    issued_at: i64,
    deadline_at: i64,
) -> Result<AgentCommandEnvelope, FleetError> {
    let target = target_from_db(tx, &intent.target_id).await?;
    let profile_id = parse_id::<ProfileId>(&intent.profile_id)?;
    let host_id = parse_id::<HostId>(&candidate.host_id)?;
    let backend_id = parse_id::<BackendId>(&candidate.backend_id)?;
    let host_epoch = HostEpoch::new(
        u64::try_from(candidate.host_epoch)
            .map_err(|_| FleetError::Invariant("invalid host epoch"))?,
    )
    .map_err(|_| FleetError::Invariant("invalid host epoch"))?;
    let generation = Generation::new(
        u64::try_from(generation).map_err(|_| FleetError::Invariant("invalid generation"))?,
    )
    .map_err(|_| FleetError::Invariant("invalid generation"))?;
    let profile_revision = Revision::new(
        u64::try_from(candidate.profile_revision)
            .map_err(|_| FleetError::Invariant("invalid profile revision"))?,
    )
    .map_err(|_| FleetError::Invariant("invalid profile revision"))?;
    let command_id = CommandId::try_new(command_id)
        .map_err(|_| FleetError::Invariant("generated nil command ID"))?;
    let operation_id = parse_id::<OperationId>(&intent.id)?;
    let authority_session_id = candidate
        .authority_session_id
        .parse::<AuthoritySessionId>()
        .map_err(|_| FleetError::Invariant("invalid authority session ID"))?;
    let incarnation = candidate
        .control_plane_incarnation
        .parse::<ControlPlaneIncarnation>()
        .map_err(|_| FleetError::Invariant("invalid control-plane incarnation"))?;
    let runtime_kind = parse_runtime_kind(&candidate.runtime_kind)?;
    let execution_os = parse_execution_os(&candidate.execution_os)?;
    let architecture = parse_architecture(&candidate.architecture)?;
    let mode = match candidate.mode.as_str() {
        "ephemeral" => RunnerMode::Ephemeral,
        "persistent" => RunnerMode::Persistent,
        _ => return Err(FleetError::Invariant("invalid profile mode")),
    };
    let image = ImageReference::try_from(candidate.image.clone())
        .map_err(|_| FleetError::Invariant("invalid profile image"))?;
    let labels = serde_json::from_str::<Vec<String>>(&candidate.labels_json)
        .map_err(|_| FleetError::Invariant("invalid profile labels"))?
        .into_iter()
        .map(|label| {
            UpstreamText::new(label).map_err(|_| FleetError::Invariant("invalid profile label"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let configuration = effective_configuration(candidate)?;
    let resource_request = ResourceRequest::new(
        u32::try_from(candidate.cpu_millis)
            .map_err(|_| FleetError::Invariant("invalid profile CPU"))?,
        u64::try_from(candidate.memory_mib)
            .map_err(|_| FleetError::Invariant("invalid profile memory"))?,
        u64::try_from(candidate.disk_bytes)
            .map_err(|_| FleetError::Invariant("invalid profile disk"))?,
    )
    .map_err(|_| FleetError::Invariant("invalid profile resources"))?;
    let allocation_ids = allocation_ids
        .iter()
        .map(|id| parse_id::<AllocationId>(id))
        .collect::<Result<Vec<_>, _>>()?;
    let operation = AgentOperation::PrepareEnvironment(PrepareEnvironment {
        execution_profile_id: profile_id,
        profile_revision,
        workload: match intent.kind.as_str() {
            "ci_runner" => PreparedWorkload::CiRunner,
            "fix_sandbox" => PreparedWorkload::FixSandbox,
            _ => return Err(FleetError::Invariant("unknown workload kind")),
        },
        target,
        runtime_kind,
        execution_os,
        architecture,
        mode,
        image,
        labels,
        configuration,
        resource_request,
        allocation_ids,
    });
    Ok(AgentCommandEnvelope {
        protocol_version: ProtocolVersion::new(1)
            .map_err(|_| FleetError::Invariant("invalid protocol version"))?,
        command_id,
        operation_id,
        idempotency_key: IdempotencyKey::parse(format!("prepare:{placement_id}"))
            .map_err(|_| FleetError::Invariant("invalid command idempotency key"))?,
        host_id,
        host_epoch,
        control_plane_incarnation: incarnation,
        authority_session_id,
        scope: CommandScope::Placement {
            placement_id,
            backend_id,
            generation,
        },
        expected_revision: profile_revision,
        issued_at: WireTimestamp::from_millis(
            issued_at - crate::fleet::protocol::agent::COMMAND_CLOCK_SKEW_MILLIS,
        )
        .map_err(|_| FleetError::Invariant("invalid command issue timestamp"))?,
        deadline_at: WireTimestamp::from_millis(deadline_at)
            .map_err(|_| FleetError::Invariant("invalid command deadline"))?,
        request_hash: String::new(),
        operation,
    })
}

fn effective_configuration(candidate: &Candidate) -> Result<ExecutionConfiguration, FleetError> {
    let profile: OperatorConfiguration = serde_json::from_str(&candidate.config_json)
        .map_err(|_| FleetError::Invariant("invalid profile configuration"))?;
    let session_id = if candidate.requires_interactive {
        Some(
            candidate
                .session_id
                .as_deref()
                .ok_or(FleetError::Invariant("interactive session disappeared"))?
                .parse()
                .map_err(|_| FleetError::Invariant("invalid interactive session ID"))?,
        )
    } else {
        None
    };
    // An agent that didn't declare it would refuse the whole command, so its
    // runner starts without the pool's in-memory `/tmp` (#394).
    let in_memory_tmp = profile.in_memory_tmp
        && BackendCapabilities::parse(candidate.capabilities_json.as_bytes())
            .is_ok_and(|capabilities| capabilities.report().in_memory_tmp);
    Ok(ExecutionConfiguration {
        network: profile.network,
        session_id,
        requires_interactive: candidate.requires_interactive,
        requires_docker_socket: candidate.requires_docker_socket,
        in_memory_tmp_mib: in_memory_tmp.then_some(candidate.in_memory_tmp_mib),
    })
}

async fn target_from_db(
    tx: &mut Transaction<'_, Sqlite>,
    target_id: &str,
) -> Result<CiTarget, FleetError> {
    let Some(row) = sqlx::query(
        "SELECT kind,installation_id,repository_id,organization_id,bitbucket_connection_id,
                workspace_uuid,repository_uuid,gitlab_connection_id,gitlab_project_id,gitlab_group_id
           FROM fleet_ci_targets WHERE id=?",
    )
    .bind(target_id)
    .fetch_optional(&mut **tx)
    .await?
    else {
        return Err(FleetError::NotFound);
    };
    let kind: String = row.get("kind");
    match kind.as_str() {
        "github_repository" => Ok(CiTarget::GithubRepository {
            installation_id: ExternalId::try_from(
                u64::try_from(row.get::<i64, _>("installation_id"))
                    .map_err(|_| FleetError::Invariant("invalid target installation ID"))?,
            )
            .map_err(|_| FleetError::Invariant("invalid target installation ID"))?,
            repository_id: ExternalId::try_from(
                u64::try_from(row.get::<i64, _>("repository_id"))
                    .map_err(|_| FleetError::Invariant("invalid target repository ID"))?,
            )
            .map_err(|_| FleetError::Invariant("invalid target repository ID"))?,
        }),
        "github_organization" => Ok(CiTarget::GithubOrganization {
            installation_id: ExternalId::try_from(
                u64::try_from(row.get::<i64, _>("installation_id"))
                    .map_err(|_| FleetError::Invariant("invalid target installation ID"))?,
            )
            .map_err(|_| FleetError::Invariant("invalid target installation ID"))?,
            organization_id: ExternalId::try_from(
                u64::try_from(row.get::<i64, _>("organization_id"))
                    .map_err(|_| FleetError::Invariant("invalid target organization ID"))?,
            )
            .map_err(|_| FleetError::Invariant("invalid target organization ID"))?,
        }),
        "bitbucket_workspace" | "bitbucket_repository" => {
            let connection_id =
                BitbucketConnectionId::new(row.get::<String, _>("bitbucket_connection_id"))
                    .map_err(|_| FleetError::Invariant("invalid Bitbucket connection ID"))?;
            let workspace_uuid = uuid::Uuid::parse_str(
                row.get::<String, _>("workspace_uuid")
                    .trim_matches(['{', '}']),
            )
            .map_err(|_| FleetError::Invariant("invalid Bitbucket workspace UUID"))?;
            let workspace_uuid = NonNilTargetUuid::new(workspace_uuid)
                .map_err(|_| FleetError::Invariant("nil Bitbucket workspace UUID"))?;
            if kind == "bitbucket_workspace" {
                Ok(CiTarget::BitbucketWorkspace {
                    connection_id,
                    workspace_uuid,
                })
            } else {
                let repository_uuid = uuid::Uuid::parse_str(
                    row.get::<String, _>("repository_uuid")
                        .trim_matches(['{', '}']),
                )
                .map_err(|_| FleetError::Invariant("invalid Bitbucket repository UUID"))?;
                Ok(CiTarget::BitbucketRepository {
                    connection_id,
                    workspace_uuid,
                    repository_uuid: NonNilTargetUuid::new(repository_uuid)
                        .map_err(|_| FleetError::Invariant("nil Bitbucket repository UUID"))?,
                })
            }
        }
        "gitlab_project" | "gitlab_group" => {
            let connection_id =
                GitlabConnectionId::new(row.get::<String, _>("gitlab_connection_id"))
                    .map_err(|_| FleetError::Invariant("invalid GitLab connection ID"))?;
            if kind == "gitlab_project" {
                Ok(CiTarget::GitlabProject {
                    connection_id,
                    project_id: ExternalId::try_from(
                        u64::try_from(row.get::<i64, _>("gitlab_project_id"))
                            .map_err(|_| FleetError::Invariant("invalid GitLab project ID"))?,
                    )
                    .map_err(|_| FleetError::Invariant("invalid GitLab project ID"))?,
                })
            } else {
                Ok(CiTarget::GitlabGroup {
                    connection_id,
                    group_id: ExternalId::try_from(
                        u64::try_from(row.get::<i64, _>("gitlab_group_id"))
                            .map_err(|_| FleetError::Invariant("invalid GitLab group ID"))?,
                    )
                    .map_err(|_| FleetError::Invariant("invalid GitLab group ID"))?,
                })
            }
        }
        _ => Err(FleetError::Invariant("invalid target kind")),
    }
}

fn parse_runtime_kind(value: &str) -> Result<RuntimeKind, FleetError> {
    match value {
        "docker" => Ok(RuntimeKind::Docker),
        "tart_vm" => Ok(RuntimeKind::TartVm),
        "native_process" => Ok(RuntimeKind::NativeProcess),
        _ => Err(FleetError::Invariant("invalid runtime kind")),
    }
}

fn parse_execution_os(value: &str) -> Result<ExecutionOs, FleetError> {
    match value {
        "linux" => Ok(ExecutionOs::Linux),
        "macos" => Ok(ExecutionOs::Macos),
        "windows" => Ok(ExecutionOs::Windows),
        _ => Err(FleetError::Invariant("invalid execution OS")),
    }
}

fn parse_architecture(value: &str) -> Result<Architecture, FleetError> {
    match value {
        "x64" => Ok(Architecture::X64),
        "arm64" => Ok(Architecture::Arm64),
        _ => Err(FleetError::Invariant("invalid architecture")),
    }
}

fn parse_id<T>(value: &str) -> Result<T, FleetError>
where
    T: std::str::FromStr<Err = FleetIdParseError>,
{
    value
        .parse::<T>()
        .map_err(|error| FleetError::InvalidIdentifier(error.to_string()))
}

#[cfg(test)]
#[path = "admission_tests.rs"]
mod admission_tests;

fn new_id<T>() -> Result<T, FleetError>
where
    T: TryFrom<Uuid, Error = super::ids::NilFleetUuid>,
{
    T::try_from(Uuid::new_v4()).map_err(|_| FleetError::Invariant("generated nil UUID"))
}

trait ResourceAmountExt {
    fn fits_request(self, request: ResourceAmount) -> bool;
}

impl ResourceAmountExt for ResourceAmount {
    fn fits_request(self, request: ResourceAmount) -> bool {
        self.cpu_millis() >= request.cpu_millis()
            && self.memory_mib() >= request.memory_mib()
            && self.disk_bytes() >= request.disk_bytes()
    }
}
