//! Reconciler-side placement driving.
//!
//! Admission creates a placement and its prepare command. Everything after
//! that, such as starting the runner once upstream registration exists,
//! inspecting it and cleaning it up, is a command the reconciler issues
//! through here. Commands are sealed to the host's current session, so a host
//! without live work authority gets no command at all. A host with authority
//! gets no new work (a start) while a placement on it is uncertain, only the
//! commands that settle it (#316).

use sqlx::{Row as _, SqlitePool};
use uuid::Uuid;

use super::{
    FleetError,
    failure::{PlacementFailure, fail_placement},
    ids::{
        AuthoritySessionId, BackendId, BootstrapReference, CommandId, ControlPlaneIncarnation,
        Generation, HostEpoch, HostId, OperationId, PlacementId, PreparedEnvironmentId, Revision,
    },
    protocol::{
        agent::{AgentCommandEnvelope, AgentOperation, CommandScope, PrepareEnvironment},
        outcomes::{AgentCommandResult, CommandOutcome, DiagnosticCode, SuccessEvidence},
        primitives::{IdempotencyKey, ProtocolVersion, WireTimestamp},
    },
    registry::DELIVERY_MARGIN_MILLIS,
};
use crate::Vault;

/// A placement as the reconciler sees it.
#[derive(Debug, Clone)]
pub struct Placement {
    pub id: PlacementId,
    pub workload_id: String,
    pub host_id: HostId,
    pub state: String,
    pub runner_id: Option<String>,
    pub pool_id: String,
    pub profile_id: String,
    pub target_id: String,
    pub runtime_kind: String,
    pub mode: String,
    pub labels: Vec<String>,
    pub updated_at: i64,
}

/// What [`placements`] and [`ended_placements_to_finish`] read of a
/// placement: `$from` (the placements `p`, or what leads to them), then
/// `$filter` (its `WHERE` and `ORDER BY`). With three arguments, the first is
/// more columns to select.
macro_rules! select_placements {
    ($from:literal, $filter:expr) => {
        select_placements!("", $from, $filter)
    };
    ($columns:literal, $from:literal, $filter:expr) => {
        concat!(
            "SELECT p.id,p.workload_id,p.host_id,p.state,p.runner_id,p.target_id,p.updated_at,i.pool_id,i.profile_id,
                    pr.runtime_kind,pr.mode,pr.labels_json",
            $columns,
            "
               FROM ",
            $from,
            "
               JOIN workload_intents i ON i.id=p.intent_id
               JOIN pool_execution_profiles pr ON pr.id=i.profile_id
             ",
            $filter
        )
    };
}

/// A command that no result has settled yet.
macro_rules! open_command {
    ($alias:literal) => {
        concat!(
            $alias,
            ".state IN ('pending','delivered','accepted','running')"
        )
    };
}

/// The placement's machine holds live work authority on the placement's own
/// epoch: the only machine a command to this placement is not refused by
/// (`issue_command`), so the one the end worker (#410) may ask. `?1` is now.
macro_rules! machine_takes_commands {
    () => {
        "EXISTS (SELECT 1 FROM fleet_hosts h WHERE h.id=p.host_id AND h.authority_expires_at>?1
                  AND h.agent_session_id IS NOT NULL AND h.authority_incarnation IS NOT NULL
                  AND h.epoch=p.host_epoch)"
    };
}

/// The running placements of ephemeral GitHub runners whose job the webhook
/// has ended (#410): the runner row is not busy, is `online` or `idle`, not
/// deleted, holds no current job and has a last one (an ephemeral runner never
/// has one before its job), on a machine that can be asked now (`?1`), with no
/// inspect open. At most `?2`, the most recently ended first (the webhook sets
/// the runner's `updated_at`), so jobs that have used up their looks never crowd
/// out a new one. The last job comes as `last_job_id`.
///
/// Led by the placements in `running` (`workload_placements_state_idx`: tens,
/// not the history), then the runner by its primary key.
pub const ENDED_RUNNER_HINTS: &str = select_placements!(
    ",r.last_job_id",
    "workload_placements p JOIN runners r ON r.id=p.workload_id",
    concat!(
        "WHERE p.state='running' AND r.ci_platform='github' AND r.ephemeral=1 AND pr.mode='ephemeral'
           AND r.busy=0 AND r.current_job_id IS NULL AND r.last_job_id IS NOT NULL
           AND r.status IN ('online','idle') AND r.deleted_at IS NULL
           AND ",
        machine_takes_commands!(),
        "
           AND NOT EXISTS (SELECT 1 FROM host_commands c
                            WHERE c.placement_id=p.id AND c.kind='inspect' AND ",
        open_command!("c"),
        ")
          ORDER BY r.updated_at DESC,p.id LIMIT ?2"
    )
);

/// The placements whose newest inspect the agent answered with
/// `resource_unavailable` (the runner is gone) and that have no cleanup command
/// at all yet, on a machine that can be asked now (`?1`), at most `?2` (#410).
/// The caller confirms with [`reported_gone`], which is exact; this reads only
/// the newest inspect's own result, so a placement whose inspects fail for any
/// other reason is never returned, and costs nothing here, however long its
/// history.
///
/// Led by the `running` and `stopped` placements, then the placement's own
/// commands (`host_commands_placement_idx`, whose last column is the cursor,
/// so the newest inspect is one step).
pub const GONE_WITHOUT_CLEANUP: &str = select_placements!(
    "workload_placements p",
    concat!(
        "WHERE p.state IN ('running','stopped')
           AND NOT EXISTS (SELECT 1 FROM host_commands c WHERE c.placement_id=p.id AND c.kind='cleanup')
           AND (SELECT json_extract(r.result_json,'$.outcome.code')
                  FROM host_command_results r
                 WHERE r.disposition='applied'
                   AND r.command_id=(SELECT c.id FROM host_commands c
                                      WHERE c.placement_id=p.id AND c.kind='inspect'
                                      ORDER BY c.cursor DESC LIMIT 1)
                 ORDER BY r.received_at DESC LIMIT 1)='resource_unavailable'
           AND ",
        machine_takes_commands!(),
        "
          ORDER BY p.updated_at,p.id LIMIT ?2"
    )
);

/// The cleaned placements still on the finish queue, at most `?1` (#410): the
/// queue leads, so the read costs one primary-key lookup per queued
/// placement.
pub const CLEANED_TO_FINISH: &str = select_placements!(
    "placement_finish_queue q CROSS JOIN workload_placements p ON p.id=q.placement_id",
    "WHERE p.state='cleaned'
      ORDER BY p.created_at,p.id LIMIT ?1"
);

/// The failed placements to finish before any waiting request is placed (#409):
/// their room is free, their runner is not yet replaced, and it is for one
/// workflow run, or a request for such a runner waits in its pool. The
/// replacement has the turn of the failed request, so that room is its. The
/// finish queue leads, as for [`CLEANED_TO_FINISH`]. Binds nothing.
pub const FAILED_BEFORE_ADMISSION: &str = select_placements!(
    "placement_finish_queue q CROSS JOIN workload_placements p ON p.id=q.placement_id",
    "WHERE p.state='failed' AND p.local_absence_proven_at IS NOT NULL
        AND p.delayed_starts_excluded_at IS NOT NULL
        AND EXISTS (SELECT 1 FROM runners replaced
                     WHERE replaced.id=p.workload_id AND replaced.status='starting'
                       AND (replaced.target_run_id IS NOT NULL
                         OR EXISTS (SELECT 1 FROM workload_intents waiting
                                      JOIN runners asking ON asking.id=waiting.workload_id
                                     WHERE waiting.status='queued' AND waiting.pool_id=i.pool_id
                                       AND asking.target_run_id IS NOT NULL)))
      ORDER BY p.created_at,p.id"
);

/// How many inspects are open on one machine (`?1`) (#410), through the
/// poll index: the planner would take `host_commands_host_kind_issued_idx`,
/// which holds every inspect the machine was ever sent.
pub const OPEN_INSPECTS_ON_HOST: &str = concat!(
    "SELECT COUNT(*) FROM host_commands c INDEXED BY host_commands_poll_idx WHERE c.host_id=?1 AND ",
    open_command!("c"),
    " AND c.kind='inspect'"
);

/// Placements in any of `states`, oldest first.
pub async fn placements(pool: &SqlitePool, states: &[&str]) -> Result<Vec<Placement>, FleetError> {
    let states = serde_json::to_string(states).map_err(|_| FleetError::Invariant("states"))?;
    let rows = sqlx::query(select_placements!(
        "workload_placements p",
        "WHERE p.state IN (SELECT value FROM json_each(?))
          ORDER BY p.created_at,p.id"
    ))
    .bind(states)
    .fetch_all(pool)
    .await?;
    to_placements(rows)
}

/// An ephemeral GitHub runner's running placement whose job has ended
/// according to the webhook, with that job's id ([`ENDED_RUNNER_HINTS`]).
#[derive(Debug, Clone)]
pub struct EndedJob {
    pub placement: Placement,
    pub job_id: i64,
}

/// The placements of runners whose job has ended, to be inspected at once
/// ([`ENDED_RUNNER_HINTS`]). The webhook is only a hint: nothing here says
/// the runner is gone.
pub async fn ended_job_hints(
    pool: &SqlitePool,
    now: i64,
    limit: i64,
) -> Result<Vec<EndedJob>, FleetError> {
    let rows = sqlx::query(ENDED_RUNNER_HINTS)
        .bind(now)
        .bind(limit)
        .fetch_all(pool)
        .await?;
    let jobs = rows
        .iter()
        .map(|row| row.get::<i64, _>("last_job_id"))
        .collect::<Vec<_>>();
    Ok(to_placements(rows)?
        .into_iter()
        .zip(jobs)
        .map(|(placement, job_id)| EndedJob { placement, job_id })
        .collect())
}

/// The placements whose newest inspect failed and that were never sent a
/// cleanup ([`GONE_WITHOUT_CLEANUP`]).
pub async fn gone_without_cleanup(
    pool: &SqlitePool,
    now: i64,
    limit: i64,
) -> Result<Vec<Placement>, FleetError> {
    let rows = sqlx::query(GONE_WITHOUT_CLEANUP)
        .bind(now)
        .bind(limit)
        .fetch_all(pool)
        .await?;
    to_placements(rows)
}

/// The placements the agent cleaned that are still to be finished
/// ([`CLEANED_TO_FINISH`]).
pub async fn cleaned_to_finish(
    pool: &SqlitePool,
    limit: i64,
) -> Result<Vec<Placement>, FleetError> {
    let rows = sqlx::query(CLEANED_TO_FINISH)
        .bind(limit)
        .fetch_all(pool)
        .await?;
    to_placements(rows)
}

/// The failed placements to finish before any waiting request is placed
/// ([`FAILED_BEFORE_ADMISSION`]).
pub async fn failed_before_admission(pool: &SqlitePool) -> Result<Vec<Placement>, FleetError> {
    let rows = sqlx::query(FAILED_BEFORE_ADMISSION).fetch_all(pool).await?;
    to_placements(rows)
}

/// How many inspects are open on the machine.
pub async fn open_inspects_on_host(pool: &SqlitePool, host: HostId) -> Result<i64, FleetError> {
    Ok(sqlx::query_scalar(OPEN_INSPECTS_ON_HOST)
        .bind(host.to_string())
        .fetch_one(pool)
        .await?)
}

/// The ended placements (`failed`, `cleaned` or `uncertain`) the reconciler
/// still has to finish, oldest first (#259): those in the finish queue
/// (migration 0052).
///
/// A placement joins the queue when it ends, and leaves it through
/// [`finished`] once a pass has finished it in a failed or cleaned state and
/// nothing is left to do. So every failed or cleaned placement that was
/// finished, started failures included, is never read again, unless its
/// runner comes back into service. Reading and finishing every ended
/// placement on every pass made each pass's work, and the reconciler's
/// memory, grow with the fleet's history until the reconciler was killed at
/// its memory limit.
///
/// An uncertain placement stays queued, and is finished on every pass until
/// it is cleaned, as every pass did before the queue. That includes one that
/// may never be: one whose start never succeeded (no runtime identity to
/// clean up) or whose machine never gets work authority again. Those still
/// grow with the history of such failures.
pub async fn ended_placements_to_finish(pool: &SqlitePool) -> Result<Vec<Placement>, FleetError> {
    // The queue leads (`CROSS JOIN` keeps that order), so the read costs one
    // primary-key lookup per queued placement.
    let rows = sqlx::query(select_placements!(
        "placement_finish_queue q CROSS JOIN workload_placements p ON p.id=q.placement_id",
        "WHERE p.state IN ('failed','cleaned','uncertain')
          ORDER BY p.created_at,p.id"
    ))
    .fetch_all(pool)
    .await?;
    to_placements(rows)
}

/// Takes `placement` off the finish queue: a pass finished it in `state`, a
/// failed or cleaned one, and nothing is left to do for it. Answers whether
/// it was taken off. A placement that has since moved on to another state
/// stays queued, so it is finished in that state too; so does one whose
/// runner row came back into service after `finish` retired it (a late job
/// event), which the queue's trigger on `runners` could not queue again while
/// it was still queued: the next pass retires the runner again.
///
/// Nothing is left once `finish` has run for a failed or cleaned placement:
/// its runner row is retired (or replaced through a retried start), and an
/// unstarted failure's capacity released and absence recorded by
/// [`abandon_unstarted`]. A started failure's capacity and absence are the
/// agent's results' to settle, never a pass's, so a pass has nothing more
/// to do for it either.
pub async fn finished(
    pool: &SqlitePool,
    placement: PlacementId,
    state: &str,
) -> Result<bool, FleetError> {
    Ok(sqlx::query(
        "DELETE FROM placement_finish_queue
          WHERE placement_id=?1 AND ?2 IN ('failed','cleaned')
            AND EXISTS (SELECT 1 FROM workload_placements p WHERE p.id=?1 AND p.state=?2
                         AND NOT EXISTS (SELECT 1 FROM runners r WHERE r.id=p.workload_id
                                          AND r.status NOT IN ('deleted','failed')))",
    )
    .bind(placement.to_string())
    .bind(state)
    .execute(pool)
    .await?
    .rows_affected()
        == 1)
}

/// Queues the placements that ended before the finish queue existed and
/// still have something to finish: an uncertain one; one whose runner row is
/// still in service; and an unstarted failure that still holds capacity or
/// has no recorded absence. The settled ones, nearly all of them, are never
/// queued.
///
/// The sweep goes through the placements in id order, resuming after the
/// last id it reached (`placement_finish_sweep`, migration 0052; the id,
/// unlike the rowid, survives a VACUUM),
/// [`retention::BATCH_SIZE`](crate::retention::BATCH_SIZE) placements at a
/// time, each batch its own short write transaction, with
/// [`retention::BATCH_PAUSE`](crate::retention::BATCH_PAUSE) between batches
/// so other writers get the lock (#222), and at most
/// [`retention::MAX_BATCHES`](crate::retention::MAX_BATCHES) batches a call;
/// the rest waits for the next pass. Placements made since the migration are
/// queued by its triggers, and sweeping one again changes nothing. Once the
/// sweep is done, a call reads one row. Answers how many placements it
/// queued.
pub async fn queue_earlier_ended_placements(pool: &SqlitePool) -> Result<usize, FleetError> {
    use crate::retention::{BATCH_PAUSE, BATCH_SIZE, MAX_BATCHES};
    let mut queued = 0;
    for batch in 0..MAX_BATCHES {
        // Read without the write lock first: once the sweep is done, that
        // is all a pass does here.
        let Some(after) = sqlx::query_scalar::<_, String>(
            "SELECT last_id FROM placement_finish_sweep WHERE done=0",
        )
        .fetch_optional(pool)
        .await?
        else {
            break;
        };
        if batch > 0 {
            tokio::time::sleep(BATCH_PAUSE).await;
        }
        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
        let upto: Option<String> = sqlx::query_scalar(
            "SELECT MAX(id) FROM (SELECT id FROM workload_placements WHERE id>? ORDER BY id LIMIT ?)",
        )
        .bind(&after)
        .bind(BATCH_SIZE)
        .fetch_one(&mut *tx)
        .await?;
        let Some(upto) = upto else {
            // Only from where this call found it: a sweep that another
            // process moved on in the meantime is left to it.
            sqlx::query("UPDATE placement_finish_sweep SET done=1 WHERE last_id=?")
                .bind(&after)
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
            break;
        };
        // The batch is read by its id range; the unary `+` keeps the
        // planner off `workload_placements_state_idx`, which would visit
        // every ended placement in the table to find the batch's.
        let added = sqlx::query(
            "INSERT OR IGNORE INTO placement_finish_queue (placement_id)
             SELECT p.id FROM workload_placements p
              WHERE p.id>? AND p.id<=?
                AND (+p.state='uncertain'
                     OR (+p.state IN ('failed','cleaned')
                         AND EXISTS (SELECT 1 FROM runners r WHERE r.id=p.workload_id
                                      AND r.status NOT IN ('deleted','failed')))
                     OR (+p.state='failed'
                         AND NOT EXISTS (SELECT 1 FROM host_commands c
                                          WHERE c.placement_id=p.id AND c.kind='start_runner')
                         AND (p.local_absence_proven_at IS NULL
                              OR p.delayed_starts_excluded_at IS NULL
                              OR EXISTS (SELECT 1 FROM capacity_allocations a
                                          WHERE a.placement_id=p.id AND a.state!='released'))))",
        )
        .bind(&after)
        .bind(&upto)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        sqlx::query("UPDATE placement_finish_sweep SET last_id=? WHERE last_id=? AND done=0")
            .bind(&upto)
            .bind(&after)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        queued += usize::try_from(added).unwrap_or(usize::MAX);
    }
    Ok(queued)
}

fn to_placements(rows: Vec<sqlx::sqlite::SqliteRow>) -> Result<Vec<Placement>, FleetError> {
    rows.into_iter()
        .map(|row| {
            Ok(Placement {
                id: parse(row.get("id"))?,
                workload_id: row.get("workload_id"),
                host_id: parse(row.get("host_id"))?,
                state: row.get("state"),
                runner_id: row.get("runner_id"),
                pool_id: row.get("pool_id"),
                profile_id: row.get("profile_id"),
                target_id: row.get("target_id"),
                runtime_kind: row.get("runtime_kind"),
                mode: row.get("mode"),
                labels: serde_json::from_str(row.get("labels_json"))
                    .map_err(|_| FleetError::Invariant("profile labels"))?,
                updated_at: row.get("updated_at"),
            })
        })
        .collect()
}

/// The environment the agent prepared for this placement, from the prepare
/// command's successful result.
pub async fn prepared_environment(
    pool: &SqlitePool,
    placement: PlacementId,
) -> Result<Option<PreparedEnvironmentId>, FleetError> {
    Ok(succeeded_evidence(pool, placement, "prepare_environment")
        .await?
        .and_then(|evidence| match evidence {
            SuccessEvidence::PreparedEnvironment {
                prepared_environment_id,
            } => Some(prepared_environment_id),
            _ => None,
        }))
}

/// What the placement was prepared with, from its prepare command.
pub async fn prepared_with(
    pool: &SqlitePool,
    placement: PlacementId,
) -> Result<Option<PrepareEnvironment>, FleetError> {
    let Some(json) = sqlx::query_scalar::<_, String>(
        "SELECT payload_json FROM host_commands WHERE placement_id=? AND kind='prepare_environment'
          ORDER BY cursor DESC LIMIT 1",
    )
    .bind(placement.to_string())
    .fetch_optional(pool)
    .await?
    else {
        return Ok(None);
    };
    let envelope: AgentCommandEnvelope =
        serde_json::from_str(&json).map_err(|_| FleetError::Invariant("stored command"))?;
    Ok(match envelope.operation {
        AgentOperation::PrepareEnvironment(prepare) => Some(prepare),
        _ => None,
    })
}

/// Whether the placement's host can take its start right now: it holds live
/// work authority in the placement's epoch, and no placement on it is
/// uncertain ([`crate::fleet_host_takes_new_work!`]). The reconciler checks
/// this before it mints an upstream registration; [`issue_command`] checks
/// it again in the transaction that issues the start.
pub async fn host_has_authority(
    pool: &SqlitePool,
    placement: PlacementId,
) -> Result<bool, FleetError> {
    Ok(sqlx::query_scalar::<_, bool>(concat!(
        "SELECT h.authority_expires_at>? AND p.host_epoch=h.epoch AND ",
        crate::fleet_host_takes_new_work!("h"),
        " FROM workload_placements p JOIN fleet_hosts h ON h.id=p.host_id WHERE p.id=?"
    ))
    .bind(crate::now_millis() + 5_000)
    .bind(placement.to_string())
    .fetch_optional(pool)
    .await?
    .unwrap_or(false))
}

/// Whether the placement's host has an agent session that declared it cleans
/// by placement (`AgentOperation::CleanupPlacement`, #331). The reconciler
/// checks this before it issues one, so an older agent sees nothing new: no
/// command, no refusal logged or counted. [`issue_command`] checks it again
/// in its own transaction, which an agent replaced in between can't race.
pub async fn host_cleans_by_placement(
    pool: &SqlitePool,
    placement: PlacementId,
) -> Result<bool, FleetError> {
    Ok(sqlx::query_scalar::<_, bool>(
        "SELECT h.cleans_by_placement FROM workload_placements p JOIN fleet_hosts h ON h.id=p.host_id
          WHERE p.id=?",
    )
    .bind(placement.to_string())
    .fetch_optional(pool)
    .await?
    .unwrap_or(false))
}

/// Whether the placement's machine can be asked about it now: it has live work
/// authority, and the placement is of its current epoch. A command it can't take
/// would be refused, logged and counted.
pub async fn machine_can_be_asked(
    pool: &SqlitePool,
    placement: PlacementId,
) -> Result<bool, FleetError> {
    Ok(sqlx::query_scalar(concat!(
        "SELECT EXISTS (SELECT 1 FROM workload_placements p WHERE p.id=?2 AND ",
        machine_takes_commands!(),
        ")"
    ))
    .bind(crate::now_millis())
    .bind(placement.to_string())
    .fetch_one(pool)
    .await?)
}

/// Evidence from the latest applied, successful command of `kind`.
pub async fn succeeded_evidence(
    pool: &SqlitePool,
    placement: PlacementId,
    kind: &str,
) -> Result<Option<SuccessEvidence>, FleetError> {
    let Some(json) = sqlx::query_scalar::<_, String>(
        "SELECT r.result_json FROM host_command_results r JOIN host_commands c ON c.id=r.command_id
          WHERE c.placement_id=? AND c.kind=? AND c.state='succeeded' AND r.disposition='applied'
          ORDER BY r.received_at DESC LIMIT 1",
    )
    .bind(placement.to_string())
    .bind(kind)
    .fetch_optional(pool)
    .await?
    else {
        return Ok(None);
    };
    let result: AgentCommandResult =
        serde_json::from_str(&json).map_err(|_| FleetError::Invariant("stored result"))?;
    Ok(match result.outcome {
        CommandOutcome::Succeeded { evidence } => Some(*evidence),
        _ => None,
    })
}

/// Whether the newest result of `kind` reported the runtime object gone: a
/// failed inspect with `resource_unavailable` means it exited or was removed.
pub async fn reported_gone(
    pool: &SqlitePool,
    placement: PlacementId,
    kind: &str,
) -> Result<bool, FleetError> {
    let mut connection = pool.acquire().await?;
    reported_gone_on(&mut connection, placement, kind).await
}

async fn reported_gone_on(
    connection: &mut sqlx::SqliteConnection,
    placement: PlacementId,
    kind: &str,
) -> Result<bool, FleetError> {
    let Some(json) = sqlx::query_scalar::<_, String>(
        "SELECT r.result_json FROM host_command_results r JOIN host_commands c ON c.id=r.command_id
          WHERE c.placement_id=? AND c.kind=? AND r.disposition='applied'
          ORDER BY r.received_at DESC LIMIT 1",
    )
    .bind(placement.to_string())
    .bind(kind)
    .fetch_optional(connection)
    .await?
    else {
        return Ok(false);
    };
    let result: AgentCommandResult =
        serde_json::from_str(&json).map_err(|_| FleetError::Invariant("stored result"))?;
    Ok(matches!(
        result.outcome,
        CommandOutcome::Failed {
            code: crate::fleet::protocol::outcomes::FailureCode::ResourceUnavailable,
            ..
        }
    ))
}

/// The diagnostic code of the newest applied result of the placement's `kind`
/// command, when that result is a failure that carries one (#139): a GitLab
/// runner's `IdleExpired` or `RegistrationRefused`. `None` when there is no
/// such result, it did not fail, or it failed without a diagnostic (a
/// completed GitLab runner).
pub async fn reported_diagnostic(
    pool: &SqlitePool,
    placement: PlacementId,
    kind: &str,
) -> Result<Option<DiagnosticCode>, FleetError> {
    let Some(json) = sqlx::query_scalar::<_, String>(
        "SELECT r.result_json FROM host_command_results r JOIN host_commands c ON c.id=r.command_id
          WHERE c.placement_id=? AND c.kind=? AND r.disposition='applied'
          ORDER BY r.received_at DESC LIMIT 1",
    )
    .bind(placement.to_string())
    .bind(kind)
    .fetch_optional(pool)
    .await?
    else {
        return Ok(None);
    };
    let result: AgentCommandResult =
        serde_json::from_str(&json).map_err(|_| FleetError::Invariant("stored result"))?;
    Ok(match result.outcome {
        CommandOutcome::Failed {
            diagnostic: Some(diagnostic),
            ..
        } => Some(diagnostic.code),
        _ => None,
    })
}

/// State of the newest command of `kind` for this placement, if any.
pub async fn command_state(
    pool: &SqlitePool,
    placement: PlacementId,
    kind: &str,
) -> Result<Option<(String, i64)>, FleetError> {
    Ok(sqlx::query_as(
        "SELECT state,issued_at FROM host_commands WHERE placement_id=? AND kind=?
          ORDER BY cursor DESC LIMIT 1",
    )
    .bind(placement.to_string())
    .bind(kind)
    .fetch_optional(pool)
    .await?)
}

/// Why [`issue_command`] issued nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IssueRefusal {
    /// There is no such placement.
    UnknownPlacement,
    /// The placement's host holds no live work authority: it is offline, or
    /// its session ended.
    NoAuthority,
    /// The placement is on an earlier epoch of its host (the host was
    /// recovered or re-enrolled since). Only a cleanup reaches it: the agent
    /// finds what to clean by the placement, and only its `Cleaned` proof
    /// settles anything. That is either a cleanup of the runtime object its
    /// confirmed start reported, or, on an agent that declared it, a cleanup
    /// by placement for a start that was never confirmed (#331); an older
    /// agent's placement of that kind waits for an administrator's repair.
    StaleEpoch,
    /// A cleanup addressed by placement for a host whose agent session did
    /// not declare that it cleans by placement (#331). An older agent refuses
    /// the form, so it is never sent one.
    CleanupByPlacementUnsupported,
    /// New work (a start) for a host that takes none while a placement on it
    /// is uncertain.
    NewWorkWithheld,
}

impl IssueRefusal {
    /// The reason, as logged.
    pub const fn reason(self) -> &'static str {
        match self {
            Self::UnknownPlacement => "the placement does not exist",
            Self::NoAuthority => "the machine holds no work authority",
            Self::StaleEpoch => "the placement is on an earlier epoch of its machine",
            Self::CleanupByPlacementUnsupported => {
                "the machine's agent does not clean a placement by placement"
            }
            Self::NewWorkWithheld => {
                "the machine takes no new work while a placement on it is uncertain"
            }
        }
    }
}

impl std::fmt::Display for IssueRefusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.reason())
    }
}

/// What [`issue_command`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use]
pub enum IssuedCommand {
    /// The command was issued.
    Issued(CommandId),
    /// A command with this idempotency key already exists, or, for a cleanup
    /// (of either form), the placement has one its machine can still carry
    /// out. This is benign: the reconciler re-issues a cleanup or inspect on
    /// every pass, with the same key all through its time bucket.
    Duplicate,
    /// Nothing was issued, for this reason. The refusal was logged and
    /// counted on the host (`fleet_hosts.refused_command_count`).
    Refused(IssueRefusal),
    /// A cleanup (of either form) was not issued because an open job names
    /// the placement's runner: cleaning it up would kill the job (#421). It
    /// is asked again by every pass until the job has ended, and holds its
    /// place and its machine's budget meanwhile. This is neither a refusal
    /// nor a fault, so it is not logged as a warning or counted.
    Withheld,
}

impl IssuedCommand {
    /// The command issued now, if one was.
    pub const fn issued(self) -> Option<CommandId> {
        match self {
            Self::Issued(command_id) => Some(command_id),
            Self::Duplicate | Self::Refused(_) | Self::Withheld => None,
        }
    }
}

/// Issues a command for a placement, sealed to its host's current session.
///
/// The host must hold live work authority. A cleanup by placement is refused
/// unless the host's agent session declared it cleans by placement. A command
/// for a placement on an earlier epoch of the host is refused unless it is a
/// cleanup (of either form), and a start is refused while any placement on
/// the host is uncertain
/// ([`crate::fleet_host_takes_new_work!`]), checked in this transaction so a
/// placement going uncertain can't race it. A refusal is logged and counted
/// on the host in the same transaction; a duplicate idempotency key is
/// neither.
///
/// A placement has one cleanup (of either form) at a time: while its machine can
/// still carry one out, another is a duplicate whatever its key. The key is the
/// minute, so without this a cleanup that waited while the minute changed was sent
/// twice. One that got lost on its way can't be told from one under way, so it is
/// asked for again once its deadline has passed.
///
/// A cleanup is withheld, as neither, while an open job names the placement's
/// runner ([`IssuedCommand::Withheld`], #421): this is the one place the
/// reconciler's pass and any faster worker meet it. It is not withheld once the
/// placement's last inspect reported the runner gone: nothing is left to kill.
pub async fn issue_command(
    pool: &SqlitePool,
    placement: PlacementId,
    operation: AgentOperation,
    idempotency_key: &str,
    ttl_ms: i64,
) -> Result<IssuedCommand, FleetError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let now = crate::now_millis();
    let kind = operation.database_kind();
    let row = sqlx::query(concat!(
        "SELECT p.intent_id,p.host_id,p.backend_id,p.generation,p.profile_revision,h.epoch,
                p.host_epoch AS placement_epoch,h.agent_session_id,h.authority_incarnation,
                h.cleans_by_placement,
                COALESCE(h.authority_expires_at>? AND h.agent_session_id IS NOT NULL
                         AND h.authority_incarnation IS NOT NULL,0) AS authorized,
                p.host_epoch=h.epoch AS current_epoch,
                ",
        crate::fleet_host_takes_new_work!("h"),
        " AS takes_new_work
           FROM workload_placements p JOIN fleet_hosts h ON h.id=p.host_id
          WHERE p.id=?"
    ))
    .bind(now)
    .bind(placement.to_string())
    .fetch_optional(&mut *tx)
    .await?;
    // A job that holds the runner keeps it from any cleanup, whatever the
    // machine's authority: nothing is asked of the machine, so nothing is
    // refused or counted either (#421).
    if row.is_some()
        && matches!(
            operation,
            AgentOperation::Cleanup { .. } | AgentOperation::CleanupPlacement
        )
        // A runner whose last inspect reported it gone has exited, so no job
        // of it can be killed any more, whatever its record says (the
        // `completed` event may be late or lost). It is cleaned up at once,
        // as before, so a plain pool's place and budget are not held for it.
        // Asked first: it reads this placement's own results only.
        && !reported_gone_on(&mut tx, placement, "inspect").await?
        && open_job_names_runner_of(&mut tx, placement).await?
    {
        tx.rollback().await?;
        tracing::debug!(
            placement = %placement,
            "cleanup withheld: an open job names the placement's runner"
        );
        return Ok(IssuedCommand::Withheld);
    }
    let checked = match row {
        None => Err(IssueRefusal::UnknownPlacement),
        Some(row) if !row.get::<bool, _>("authorized") => Err(IssueRefusal::NoAuthority),
        Some(row)
            if !row.get::<bool, _>("cleans_by_placement")
                && matches!(operation, AgentOperation::CleanupPlacement) =>
        {
            Err(IssueRefusal::CleanupByPlacementUnsupported)
        }
        Some(row)
            if !row.get::<bool, _>("current_epoch")
                && !matches!(
                    operation,
                    AgentOperation::Cleanup { .. } | AgentOperation::CleanupPlacement
                ) =>
        {
            Err(IssueRefusal::StaleEpoch)
        }
        Some(row)
            if !row.get::<bool, _>("takes_new_work")
                && matches!(
                    operation,
                    AgentOperation::StartRunner(_) | AgentOperation::PrepareEnvironment(_)
                ) =>
        {
            Err(IssueRefusal::NewWorkWithheld)
        }
        Some(row) => Ok(row),
    };
    let row = match checked {
        Ok(row) => row,
        Err(refusal) => return refuse(tx, placement, kind, refusal).await,
    };
    if matches!(
        operation,
        AgentOperation::Cleanup { .. } | AgentOperation::CleanupPlacement
    ) && sqlx::query_scalar::<_, bool>(OPEN_CLEANUP_OF_PLACEMENT)
        .bind(placement.to_string())
        .bind(now)
        .bind(now + DELIVERY_MARGIN_MILLIS)
        .fetch_one(&mut *tx)
        .await?
    {
        tx.rollback().await?;
        return Ok(IssuedCommand::Duplicate);
    }
    let command_id =
        CommandId::try_new(Uuid::new_v4()).map_err(|_| FleetError::Invariant("command ID"))?;
    let deadline = now + ttl_ms;
    let host_id: HostId = parse(row.get("host_id"))?;
    let backend_id: BackendId = parse(row.get("backend_id"))?;
    let generation = Generation::new(counter(row.get("generation"))?)
        .map_err(|_| FleetError::Invariant("generation"))?;
    let envelope = AgentCommandEnvelope {
        protocol_version: ProtocolVersion::new(1)
            .map_err(|_| FleetError::Invariant("protocol version"))?,
        command_id,
        operation_id: parse::<OperationId>(row.get("intent_id"))?,
        idempotency_key: IdempotencyKey::parse(idempotency_key.to_owned())
            .map_err(|_| FleetError::InvalidRequest("idempotency key"))?,
        host_id,
        host_epoch: HostEpoch::new(counter(row.get("epoch"))?)
            .map_err(|_| FleetError::Invariant("epoch"))?,
        control_plane_incarnation: parse::<ControlPlaneIncarnation>(
            row.get("authority_incarnation"),
        )?,
        authority_session_id: parse::<AuthoritySessionId>(row.get("agent_session_id"))?,
        scope: CommandScope::Placement {
            placement_id: placement,
            backend_id,
            generation,
        },
        expected_revision: Revision::new(counter(row.get("profile_revision"))?)
            .map_err(|_| FleetError::Invariant("revision"))?,
        issued_at: timestamp(now - crate::fleet::protocol::agent::COMMAND_CLOCK_SKEW_MILLIS)?,
        deadline_at: timestamp(deadline)?,
        request_hash: String::new(),
        operation,
    }
    .seal_hash()
    .map_err(|_| FleetError::InvalidRequest("command shape"))?;
    let inserted = sqlx::query(
        "INSERT INTO host_commands
         (id,operation_id,scope,placement_id,host_id,backend_id,host_epoch,generation,kind,
          protocol_version,request_hash,payload_json,expected_revision,issued_at,deadline_at,idempotency_key)
         VALUES (?,?,'placement',?,?,?,?,?,?,1,?,?,?,?,?,?)
         ON CONFLICT(host_id,idempotency_key) DO NOTHING",
    )
    .bind(command_id.to_string())
    .bind(envelope.operation_id.to_string())
    .bind(placement.to_string())
    .bind(host_id.to_string())
    .bind(backend_id.to_string())
    // The row keeps the placement's epoch, which its key references; the
    // envelope is sealed to the host's current one, which the agent checks.
    // They differ only for a cleanup of a placement from an earlier epoch.
    .bind(row.get::<i64, _>("placement_epoch"))
    .bind(row.get::<i64, _>("generation"))
    .bind(kind)
    .bind(&envelope.request_hash)
    .bind(serde_json::to_string(&envelope).map_err(|_| FleetError::Invariant("envelope"))?)
    .bind(row.get::<i64, _>("profile_revision"))
    .bind(now)
    .bind(deadline)
    .bind(idempotency_key)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    tx.commit().await?;
    Ok(if inserted == 1 {
        IssuedCommand::Issued(command_id)
    } else {
        IssuedCommand::Duplicate
    })
}

/// SQL: whether placement `?1` has a cleanup (of either form) that its machine
/// can still carry out now (`?2`): open, before its deadline, and sealed to the
/// authority the machine holds, since the agent refuses any other. One not yet
/// handed out must be due after `?3`, or it never will be
/// ([`DELIVERY_MARGIN_MILLIS`]). The epoch is the envelope's: for a placement from
/// an earlier epoch the row keeps the placement's.
///
/// Read through an index led by the placement: a few commands, or some thousand
/// where the machine keeps failing one cleanup a minute for days.
pub const OPEN_CLEANUP_OF_PLACEMENT: &str = concat!(
    "SELECT EXISTS (SELECT 1 FROM host_commands c JOIN fleet_hosts h ON h.id=c.host_id
      WHERE c.placement_id=?1 AND c.kind='cleanup' AND ",
    open_command!("c"),
    "   AND c.deadline_at>CASE c.state WHEN 'pending' THEN ?3 ELSE ?2 END
        AND json_extract(c.payload_json,'$.host_epoch')=h.epoch
        AND json_extract(c.payload_json,'$.authority_session_id')=h.agent_session_id
        AND json_extract(c.payload_json,'$.control_plane_incarnation')=h.authority_incarnation)"
);

/// SQL: whether an open job names the runner of placement `?1`
/// ([`crate::open_job_names_runner!`]). The runner's row is the placement's
/// workload; the jobs are read through the partial index of open jobs, which
/// the statement names so that a different plan can't scan the finished ones
/// (`workflow_jobs` is about 10 GB in production).
///
/// Not for a runner somebody ordered to stop
/// ([`crate::open_job_keeps_runner!`]).
pub const OPEN_JOB_NAMES_PLACEMENT_RUNNER: &str = concat!(
    "SELECT EXISTS (SELECT 1 FROM workload_placements p JOIN runners runner ON runner.id=p.workload_id
      WHERE p.id=?1 AND ",
    crate::open_job_keeps_runner!("runner"),
    ")"
);

async fn open_job_names_runner_of(
    tx: &mut sqlx::SqliteConnection,
    placement: PlacementId,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(OPEN_JOB_NAMES_PLACEMENT_RUNNER)
        .bind(placement.to_string())
        .fetch_one(tx)
        .await
}

/// Records a refused [`issue_command`]: counted on the placement's host in
/// the transaction that refused it, then logged.
async fn refuse(
    mut tx: sqlx::Transaction<'_, sqlx::Sqlite>,
    placement: PlacementId,
    kind: &str,
    refusal: IssueRefusal,
) -> Result<IssuedCommand, FleetError> {
    sqlx::query(
        "UPDATE fleet_hosts SET refused_command_count=refused_command_count+1
          WHERE id=(SELECT host_id FROM workload_placements WHERE id=?)",
    )
    .bind(placement.to_string())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    tracing::warn!(
        placement = %placement,
        command = kind,
        reason = %refusal,
        "a command for a fleet placement was not issued"
    );
    Ok(IssuedCommand::Refused(refusal))
}

/// Seals one-time runner registration material for this placement's host.
pub async fn store_bootstrap(
    pool: &SqlitePool,
    vault: &Vault,
    placement: PlacementId,
    material: &str,
    ttl_ms: i64,
) -> Result<BootstrapReference, FleetError> {
    let reference = BootstrapReference::try_new(Uuid::new_v4())
        .map_err(|_| FleetError::Invariant("bootstrap reference"))?;
    let sealed = vault
        .seal(material)
        .map_err(|_| FleetError::Invariant("bootstrap seal"))?;
    let now = crate::now_millis();
    sqlx::query(
        "INSERT INTO fleet_bootstrap_material (reference,placement_id,host_id,sealed,created_at,expires_at)
         SELECT ?,id,host_id,?,?,? FROM workload_placements WHERE id=?",
    )
    .bind(reference.to_string())
    .bind(sealed)
    .bind(now)
    .bind(now + ttl_ms)
    .bind(placement.to_string())
    .execute(pool)
    .await?;
    Ok(reference)
}

/// Links the runner row and marks the placement as starting.
pub async fn mark_starting(
    pool: &SqlitePool,
    placement: PlacementId,
    runner_id: &str,
) -> Result<(), FleetError> {
    sqlx::query(
        "UPDATE workload_placements SET state='starting',runner_id=?,updated_at=? WHERE id=?",
    )
    .bind(runner_id)
    .bind(crate::now_millis())
    .bind(placement.to_string())
    .execute(pool)
    .await?;
    Ok(())
}

/// Ends a placement that was never told to start and frees its capacity.
/// With no start command ever issued, no runner of it can exist on the host,
/// which is the proof releasing needs. `cause` is recorded when the placement
/// first fails. Returns whether anything changed.
pub async fn abandon_unstarted(
    pool: &SqlitePool,
    placement: PlacementId,
    cause: &PlacementFailure,
) -> Result<bool, FleetError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let now = crate::now_millis();
    let id = placement.to_string();
    let started: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM host_commands WHERE placement_id=? AND kind='start_runner')",
    )
    .bind(&id)
    .fetch_one(&mut *tx)
    .await?;
    if started {
        return Ok(false);
    }
    // Recorded once, when the placement first fails; a failed placement that
    // is finished again keeps the cause it already has.
    fail_placement(
        &mut tx,
        &id,
        Some(&["preparing", "registering"]),
        cause,
        None,
        now,
    )
    .await?;
    sqlx::query(
        "UPDATE workload_placements SET state='failed',
           local_absence_proven_at=COALESCE(local_absence_proven_at,?),
           delayed_starts_excluded_at=COALESCE(delayed_starts_excluded_at,?),updated_at=?
         WHERE id=? AND state IN ('preparing','registering','failed')",
    )
    .bind(now)
    .bind(now)
    .bind(now)
    .bind(&id)
    .execute(&mut *tx)
    .await?;
    let released = sqlx::query(
        "UPDATE capacity_allocations SET state='released',released_at=?,updated_at=?
          WHERE placement_id=? AND state!='released'",
    )
    .bind(now)
    .bind(now)
    .bind(&id)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    tx.commit().await?;
    Ok(released > 0)
}

/// Moves a placement to `state` when no command result already did.
pub async fn set_state(
    pool: &SqlitePool,
    placement: PlacementId,
    from: &str,
    to: &str,
) -> Result<bool, FleetError> {
    Ok(
        sqlx::query("UPDATE workload_placements SET state=?,updated_at=? WHERE id=? AND state=?")
            .bind(to)
            .bind(crate::now_millis())
            .bind(placement.to_string())
            .bind(from)
            .execute(pool)
            .await?
            .rows_affected()
            == 1,
    )
}

fn parse<T: std::str::FromStr>(value: String) -> Result<T, FleetError> {
    value
        .parse()
        .map_err(|_| FleetError::InvalidIdentifier(value))
}

fn counter(value: i64) -> Result<u64, FleetError> {
    u64::try_from(value).map_err(|_| FleetError::Invariant("counter"))
}

fn timestamp(value: i64) -> Result<WireTimestamp, FleetError> {
    WireTimestamp::from_millis(value).map_err(|_| FleetError::Invariant("timestamp"))
}

/// The end worker's reads (#410) run every second on a database that holds the
/// whole history of the fleet (production's is about 10 GB, and slow). Each
/// must lead with an index that holds only what is live, however long the
/// history of ended placements, commands and runners grows, and must never
/// scan a table.
#[cfg(test)]
mod end_worker_plan_tests {
    use super::*;

    /// Ended placements, each with a start, inspects and a cleanup, ahead of
    /// the few live ones.
    const HISTORY: i64 = 4_000;
    const NOW: i64 = 1_800_000_000_000;

    async fn plan(pool: &SqlitePool, statement: &str) -> anyhow::Result<Vec<String>> {
        Ok(sqlx::query(sqlx::AssertSqlSafe(format!(
            "EXPLAIN QUERY PLAN {statement}"
        )))
        .fetch_all(pool)
        .await?
        .iter()
        .map(|row| row.get("detail"))
        .collect())
    }

    /// A database with `HISTORY` ended placements and, live: three running
    /// placements whose jobs have ended, one finished and cleaned but still on
    /// the finish queue, one running that is not finished.
    async fn history() -> anyhow::Result<(tempfile::TempDir, SqlitePool)> {
        let directory = tempfile::tempdir()?;
        let pool = crate::connect_database_path(&directory.path().join("gridops.sqlite")).await?;
        let mut connection = pool.acquire().await?;
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "PRAGMA foreign_keys=OFF;
             INSERT INTO fleet_hosts (id,name,host_os,architecture,enrollment_state,lifecycle_state,integrity_state,epoch,agent_session_id,authority_incarnation,authority_expires_at,created_at,updated_at)
               VALUES ('00000000-0000-4000-8000-0000000000aa','host','linux','x64','approved','active','verified',1,'session','incarnation',{later},1,1);
             INSERT INTO pool_execution_profiles (id,pool_id,name,enabled,runtime_kind,execution_os,architecture,mode,image,cpu_millis,memory_mib,disk_bytes,created_at,updated_at)
               VALUES ('profile','pool','linux',1,'docker','linux','x64','ephemeral','runner:test',1000,1024,0,1,1);
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<{total})
             INSERT INTO workload_intents (id,workload_id,generation,kind,pool_id,profile_id,target_id,expected_profile_revision,status,created_at,updated_at)
               SELECT 'intent-'||i,'workload-'||i,1,'ci_runner','pool','profile','target',1,'admitted',1,1 FROM n;
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<{total})
             INSERT INTO runners (id,pool_id,name,status,busy,last_job_id,created_at,updated_at)
               SELECT 'workload-'||i,'pool','runner-'||i,
                      CASE WHEN i>{history} THEN 'online' ELSE 'failed' END,0,
                      CASE WHEN i>{history} AND i<={ended} THEN i END,1,1 FROM n;
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<{total})
             INSERT INTO workload_placements (id,intent_id,workload_id,generation,host_id,backend_id,host_epoch,profile_revision,target_id,config_snapshot_json,cpu_millis,memory_mib,disk_bytes,state,created_at,updated_at)
               SELECT {pid},'intent-'||i,'workload-'||i,1,{host},'backend',1,1,'target','{{}}',1000,1024,0,
                      CASE WHEN i<={history} THEN 'cleaned' WHEN i={cleaned} THEN 'cleaned' ELSE 'running' END,i,i FROM n;
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<{history})
             INSERT INTO host_commands (id,operation_id,scope,placement_id,host_id,backend_id,host_epoch,generation,kind,state,protocol_version,request_hash,payload_json,expected_revision,issued_at,deadline_at,idempotency_key)
               SELECT 'inspect-'||i,'intent-'||i,'placement',{pid},{host},'backend',1,1,'inspect','failed',1,'test','{{}}',1,i,i+1,'inspect-'||i FROM n;
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<{history})
             INSERT INTO host_commands (id,operation_id,scope,placement_id,host_id,backend_id,host_epoch,generation,kind,state,protocol_version,request_hash,payload_json,expected_revision,issued_at,deadline_at,idempotency_key)
               SELECT 'cleanup-'||i,'intent-'||i,'placement',{pid},{host},'backend',1,1,'cleanup','succeeded',1,'test','{{}}',1,i,i+1,'cleanup-'||i FROM n;
             DELETE FROM placement_finish_queue;
             INSERT OR IGNORE INTO placement_finish_queue (placement_id) SELECT {pid} FROM (SELECT {cleaned} AS i);
             PRAGMA foreign_keys=ON;",
            later = NOW + 90_000,
            total = HISTORY + 5,
            history = HISTORY,
            ended = HISTORY + 4,
            cleaned = HISTORY + 4,
            pid = "'00000000-0000-4000-8000-'||printf('%012d',i)",
            host = "'00000000-0000-4000-8000-0000000000aa'",
        )))
        .execute(&mut *connection)
        .await?;
        drop(connection);
        Ok((directory, pool))
    }

    #[tokio::test]
    async fn the_end_workers_reads_lead_with_the_live_placements_not_the_history()
    -> anyhow::Result<()> {
        let (_directory, pool) = history().await?;
        for (name, statement) in [
            ("ENDED_RUNNER_HINTS", ENDED_RUNNER_HINTS),
            ("GONE_WITHOUT_CLEANUP", GONE_WITHOUT_CLEANUP),
            ("CLEANED_TO_FINISH", CLEANED_TO_FINISH),
            ("FAILED_BEFORE_ADMISSION", FAILED_BEFORE_ADMISSION),
            ("OPEN_INSPECTS_ON_HOST", OPEN_INSPECTS_ON_HOST),
        ] {
            let plan = plan(&pool, statement).await?;
            let lead = plan.first().map(String::as_str).unwrap_or_default();
            let expected = match name {
                "ENDED_RUNNER_HINTS" | "GONE_WITHOUT_CLEANUP" => {
                    "SEARCH p USING INDEX workload_placements_state_idx"
                }
                "CLEANED_TO_FINISH" | "FAILED_BEFORE_ADMISSION" => "SCAN q",
                _ => "SEARCH c USING INDEX host_commands_poll_idx",
            };
            assert!(
                lead.starts_with(expected),
                "{name} must lead with {expected}, not the history: {plan:#?}"
            );
            let scans = plan
                .iter()
                .filter(|step| {
                    step.starts_with("SCAN ")
                        && !(expected == "SCAN q" && step.starts_with("SCAN q"))
                })
                .collect::<Vec<_>>();
            assert!(scans.is_empty(), "{name} scans {scans:?}: {plan:#?}");
        }
        Ok(())
    }

    #[tokio::test]
    async fn the_end_workers_reads_return_the_live_placements_only() -> anyhow::Result<()> {
        let (_directory, pool) = history().await?;
        let hints = ended_job_hints(&pool, NOW, 20).await?;
        assert_eq!(hints.len(), 3, "the three ended running placements");
        assert!(hints.iter().all(|hint| hint.job_id > HISTORY));
        // Their inspects, if open, hold them back.
        let mut connection = pool.acquire().await?;
        sqlx::query("PRAGMA foreign_keys=OFF")
            .execute(&mut *connection)
            .await?;
        sqlx::query(
            "INSERT INTO host_commands (id,operation_id,scope,placement_id,host_id,backend_id,host_epoch,generation,kind,state,protocol_version,request_hash,payload_json,expected_revision,issued_at,deadline_at,idempotency_key)
             VALUES ('open','intent-1','placement',?,'00000000-0000-4000-8000-0000000000aa','backend',1,1,'inspect','pending',1,'test','{}',1,1,2,'open')",
        )
        .bind(hints[0].placement.id.to_string())
        .execute(&mut *connection)
        .await?;
        drop(connection);
        assert_eq!(ended_job_hints(&pool, NOW, 20).await?.len(), 2);
        assert_eq!(
            open_inspects_on_host(&pool, hints[0].placement.host_id).await?,
            1
        );
        // A machine whose authority has ended is not asked.
        assert!(ended_job_hints(&pool, NOW + 120_000, 20).await?.is_empty());
        assert_eq!(cleaned_to_finish(&pool, 20).await?.len(), 1);
        // Newest inspect failed and no cleanup: none of the live ones has a
        // failed inspect, the history all has a cleanup.
        assert!(gone_without_cleanup(&pool, NOW, 20).await?.is_empty());
        // One live placement's inspect failed for another reason: still none.
        // Failed with `resource_unavailable`: that one, and only that one.
        let live = format!("00000000-0000-4000-8000-{:012}", HISTORY + 1);
        let other = format!("00000000-0000-4000-8000-{:012}", HISTORY + 2);
        let mut connection = pool.acquire().await?;
        sqlx::query("PRAGMA foreign_keys=OFF")
            .execute(&mut *connection)
            .await?;
        for (placement, code) in [(&live, "resource_unavailable"), (&other, "permission")] {
            let id = format!("failed-{code}");
            sqlx::query(
                "INSERT INTO host_commands (id,operation_id,scope,placement_id,host_id,backend_id,host_epoch,generation,kind,state,protocol_version,request_hash,payload_json,expected_revision,issued_at,deadline_at,idempotency_key)
                 VALUES (?1,'intent-1','placement',?2,'00000000-0000-4000-8000-0000000000aa','backend',1,1,'inspect','failed',1,'test','{}',1,5000,5001,?1)",
            )
            .bind(&id)
            .bind(placement)
            .execute(&mut *connection)
            .await?;
            sqlx::query(
                "INSERT INTO host_command_results (id,command_id,result_hash,disposition,result_json,received_at)
                 VALUES (?1,?1,?1,'applied',?2,5002)",
            )
            .bind(&id)
            .bind(format!(r#"{{"outcome":{{"kind":"failed","code":"{code}","retryable":false,"diagnostic":null}}}}"#))
            .execute(&mut *connection)
            .await?;
        }
        drop(connection);
        let gone = gone_without_cleanup(&pool, NOW, 20).await?;
        assert_eq!(
            gone.iter()
                .map(|placement| placement.id.to_string())
                .collect::<Vec<_>>(),
            [live],
            "only the placement the agent reported gone"
        );
        Ok(())
    }
}
