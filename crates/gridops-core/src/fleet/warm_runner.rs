//! Which start requests an idle fleet runner could give its place to (#405).
//!
//! An idle runner is only worth giving up for a waiting job that it cannot take
//! itself, and that a queued start request would serve on the room freed. This
//! reads the first half: the machine the runner is on, and the requests that
//! could be placed there. Whether a job waits behind a request is the pool's
//! demand ([`crate::pool_demand`]), which the reconciler reads once per pool and
//! pass.

use sqlx::{Row, SqliteConnection, SqlitePool};

use super::FleetError;

/// A start request that waits for a machine.
#[derive(Clone, Debug, Eq, PartialEq, sqlx::FromRow)]
pub struct QueuedRequest {
    pub id: String,
    /// The runner it is for.
    pub runner: String,
    pub pool_id: String,
    pub profile_id: String,
    pub target_id: String,
    /// Whether its runner is for the jobs of one run only (#409).
    pub for_a_run: bool,
    /// The pool's `queue_scale_factor`, as [`crate::pool_demand`] takes it.
    pub queue_scale_factor: i64,
    /// Why it waits, as admission last recorded it.
    pub reason: Option<String>,
    /// What its runner reserves on a machine.
    pub cpu_millis: i64,
    pub memory_mib: i64,
    pub disk_bytes: i64,
}

impl QueuedRequest {
    /// Whether it waits since its own pool is full: then only the place of a runner of
    /// that pool helps.
    #[must_use]
    pub fn waits_for_its_pool(&self) -> bool {
        self.reason.as_deref() == Some("pool_capacity_exhausted")
    }

    /// Whether it waits only because a machine with room already prepares as many
    /// runners as it may.
    #[must_use]
    pub fn waits_for_a_prepare(&self) -> bool {
        self.reason.as_deref() == Some("machines_busy_preparing")
    }
}

/// A start request in the order in which admission tries them.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InLine {
    pub id: String,
    pub pool_id: String,
    pub created_at: i64,
    /// Which part of the order it is in: every request of a lower one goes first.
    pub rank: i64,
}

/// Every start request that waits, in the order in which admission tries them.
///
/// # Errors
/// The read failed.
pub async fn admission_order(connection: &mut SqliteConnection) -> Result<Vec<InLine>, FleetError> {
    Ok(sqlx::query(super::admission::QUEUED_SCAN)
        .bind(crate::now_millis())
        .bind(-1_i64)
        .fetch_all(connection)
        .await?
        .iter()
        .map(|row| InLine {
            id: row.get("id"),
            pool_id: row.get("pool_id"),
            created_at: row.get("created_at"),
            rank: row.get("rank"),
        })
        .collect())
}

/// The machine the runner `runner_id` is placed on now.
///
/// # Errors
/// The read failed.
pub async fn machine_of(pool: &SqlitePool, runner_id: &str) -> Result<Option<String>, FleetError> {
    Ok(sqlx::query_scalar(
        "SELECT host_id FROM workload_placements WHERE workload_id=? ORDER BY generation DESC LIMIT 1",
    )
    .bind(runner_id)
    .fetch_optional(pool)
    .await?)
}

/// The start requests, of any pool, that a machine `host_id` could take once it
/// has room: queued, for a CI runner, whose platform selects it and which it
/// authorizes for the request's own target. None while the machine takes no new
/// runners because its starts keep failing ([`super::start_health`]). Left out are
/// those too large for the whole machine, and those that wait because every machine
/// that could take them keeps failing starts. One that
/// [waits for a prepare](QueuedRequest::waits_for_a_prepare) is not helped by another
/// runner's place, but may take it.
///
/// # Errors
/// The read failed.
pub async fn queued_requests_on(
    pool: &SqlitePool,
    host_id: &str,
) -> Result<Vec<QueuedRequest>, FleetError> {
    let now = crate::now_millis();
    let mut tx = pool.begin().await?;
    if super::start_health::start_gate(&mut tx, host_id, now)
        .await?
        .is_some()
    {
        return Ok(Vec::new());
    }
    Ok(sqlx::query_as(concat!(
        "SELECT i.id,i.workload_id AS runner,i.pool_id,i.profile_id,i.target_id,
                EXISTS (SELECT 1 FROM runners own WHERE own.id=i.workload_id AND own.target_run_id IS NOT NULL) AS for_a_run,
                rp.queue_scale_factor,i.reason_code AS reason,
                platform.cpu_millis,platform.memory_mib,platform.disk_bytes
           FROM workload_intents i JOIN runner_pools rp ON rp.id=i.pool_id
           JOIN pool_execution_profiles platform ON platform.id=i.profile_id
          WHERE i.status='queued' AND i.kind='ci_runner'
            AND COALESCE(i.reason_code,'') !='machines_failing_starts' AND EXISTS (",
        crate::fleet_authorized_backends!("i.profile_id"),
        " AND ",
        crate::fleet_profile_selects_host!("p", "b"),
        " AND b.host_id=? AND pt.target_id=i.target_id
            AND (p.requires_interactive=0 OR g.allow_interactive=1)
            AND (p.requires_docker_socket=0 OR g.allow_docker_socket=1)
            AND EXISTS (SELECT 1 FROM host_resource_domains whole
                    WHERE whole.id=b.domain_id AND whole.host_id=b.host_id AND whole.cpu_millis>=p.cpu_millis
                      AND whole.memory_mib>=p.memory_mib AND whole.disk_bytes>=p.disk_bytes))
          ORDER BY i.pool_id,i.created_at,i.id"
    ))
    .bind(now - 45_000)
    .bind(now)
    .bind(host_id)
    .fetch_all(&mut *tx)
    .await?)
}
