//! A pool's automatic limit (#461): as many runners as its active machines have places for,
//! and the runners it still has beyond those places (#492). Also the places that runners keep
//! while GitHub gives no answer about them (#448), which change no limit.
//!
//! `runner_pools.max_count` stays the limit everything reads. For a pool with the switch on,
//! [`refresh`] writes the number there: after each change of a machine or of the pool, and at
//! the start of every pass and early round.

use sqlx::{FromRow, SqliteConnection, SqliteExecutor, SqlitePool};
use std::collections::HashMap;

use super::FleetError;

/// The most runners one pool can be set to run at once.
pub const MAX_POOL_RUNNERS: i64 = 256;

/// The highest limit `GridOps` sets itself: the most the pool's form takes, so that the pool can
/// still be edited there.
pub const MAX_AUTOMATIC: i64 = 100;

/// SQL: whether the pool `$pool` sets its limit itself. Binds nothing.
macro_rules! limit_is_automatic {
    ($pool:literal) => {
        concat!(
            "EXISTS (SELECT 1 FROM pool_execution_profiles automatic WHERE automatic.pool_id=",
            $pool,
            " AND automatic.archived_at IS NULL AND json_extract(automatic.config_json,'$.automatic_limit')=1)"
        )
    };
}

/// A machine a pool may use, and how many of the pool's runners its budget has places for.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct MachinePlaces {
    pub host_id: String,
    pub name: String,
    pub places: i64,
}

/// A platform's backend on a machine, and what one runner of the platform reserves.
#[derive(FromRow)]
pub(super) struct Backend {
    pub host_id: String,
    pub name: String,
    pub domain_id: String,
    pub cpu_millis: i64,
    pub memory_mib: i64,
    pub disk_bytes: i64,
    pub ready: bool,
}

#[derive(Clone, FromRow)]
pub(super) struct Domain {
    pub id: String,
    pub parent_domain_id: Option<String>,
    pub cpu_millis: i64,
    pub memory_mib: i64,
    pub disk_bytes: i64,
}

/// Whether the pool's limit is automatic.
pub async fn is_automatic(
    executor: impl SqliteExecutor<'_>,
    pool_id: &str,
) -> Result<bool, FleetError> {
    Ok(
        sqlx::query_scalar(concat!("SELECT ", limit_is_automatic!("?")))
            .bind(pool_id)
            .fetch_one(executor)
            .await?,
    )
}

/// Whether `GridOps` keeps the pool's limit now: it is automatic, and the pool has a fleet
/// platform that is on. With all of them off, the number is whoever's who sets it.
pub async fn is_kept_automatic(
    executor: impl SqliteExecutor<'_>,
    pool_id: &str,
) -> Result<bool, FleetError> {
    Ok(sqlx::query_scalar(concat!(
        "SELECT ",
        limit_is_automatic!("?1"),
        " AND EXISTS (SELECT 1 FROM pool_execution_profiles running
                       WHERE running.pool_id=?1 AND running.archived_at IS NULL AND running.enabled=1)"
    ))
    .bind(pool_id)
    .fetch_one(executor)
    .await?)
}

/// The active machines the pool may use, by name, with their places: the smallest of budget
/// divided by reservation over CPU, memory and disk, of the backend's resource domain and of
/// those above it. What runs there now, a heartbeat that is late and pressure don't count, so
/// they don't move the limit; a grant that placement would refuse does. Machines shared with other pools count in full: placement keeps
/// all pools together within the budget.
pub async fn machine_places(
    connection: &mut SqliteConnection,
    pool_id: &str,
) -> Result<Vec<MachinePlaces>, FleetError> {
    let mut machines: Vec<MachinePlaces> = Vec::new();
    let mut on_machine: HashMap<String, Domain> = HashMap::new();
    for backend in backends(connection, pool_id, true).await? {
        if machines
            .last()
            .is_none_or(|last| last.host_id != backend.host_id)
        {
            on_machine = domains(connection, &backend.host_id).await?;
            machines.push(MachinePlaces {
                host_id: backend.host_id.clone(),
                name: backend.name.clone(),
                places: 0,
            });
        }
        // Several platforms on one machine draw on the same budget: the roomiest counts.
        if let Some(machine) = machines.last_mut() {
            machine.places = machine.places.max(places(&on_machine, &backend));
        }
    }
    Ok(machines)
}

/// The backends the pool may use, machine by machine in the order of their names; also those of
/// machines that are paused, draining or in maintenance unless `active_only`.
pub(super) async fn backends(
    connection: &mut SqliteConnection,
    pool_id: &str,
    active_only: bool,
) -> Result<Vec<Backend>, FleetError> {
    Ok(sqlx::query_as(concat!(
        "SELECT DISTINCT h.id AS host_id,h.name,b.domain_id,p.cpu_millis,p.memory_mib,p.disk_bytes,
                b.readiness='ready' AS ready
           FROM pool_execution_profiles p
           JOIN host_backends b ON b.runtime_kind=p.runtime_kind AND b.execution_os=p.execution_os
                               AND b.architecture=p.architecture AND b.enabled=1
           JOIN fleet_hosts h ON h.id=b.host_id
           JOIN profile_ci_targets pt ON pt.profile_id=p.id AND pt.enabled=1 AND pt.revoked_at IS NULL
           JOIN host_target_grants g ON g.host_id=h.id AND g.target_id=pt.target_id
                                    AND g.allow_schedule=1 AND g.revoked_at IS NULL
          WHERE p.pool_id=?1 AND p.enabled=1 AND p.archived_at IS NULL
            AND h.enrollment_state='approved' AND h.lifecycle_state!='retired'
            AND (?2=0 OR h.lifecycle_state='active')
            AND (p.runtime_kind!='native_process' OR g.allow_native=1)
            AND (p.requires_interactive=0 OR g.allow_interactive=1)
            AND (p.requires_docker_socket=0 OR g.allow_docker_socket=1) AND ",
        crate::fleet_profile_selects_host!("p", "b"),
        " ORDER BY h.name,h.id"
    ))
    .bind(pool_id)
    .bind(active_only)
    .fetch_all(connection)
    .await?)
}

/// The machine's resource domains by id.
pub(super) async fn domains(
    connection: &mut SqliteConnection,
    host_id: &str,
) -> Result<HashMap<String, Domain>, FleetError> {
    Ok(sqlx::query_as::<_, Domain>(
        "SELECT id,parent_domain_id,cpu_millis,memory_mib,disk_bytes
           FROM host_resource_domains WHERE host_id=?",
    )
    .bind(host_id)
    .fetch_all(connection)
    .await?
    .into_iter()
    .map(|domain| (domain.id.clone(), domain))
    .collect())
}

/// How many runners of the backend's platform fit its domain and each domain above it.
pub(super) fn places(domains: &HashMap<String, Domain>, backend: &Backend) -> i64 {
    let mut fewest = MAX_POOL_RUNNERS;
    let mut next = Some(&backend.domain_id);
    // A domain has at most all the others above it: a circle in the data ends here.
    for _ in 0..domains.len() {
        let Some(domain) = next.and_then(|id| domains.get(id)) else {
            break;
        };
        for (budget, reserved) in [
            (domain.cpu_millis, backend.cpu_millis),
            (domain.memory_mib, backend.memory_mib),
            (domain.disk_bytes, backend.disk_bytes),
        ] {
            if reserved > 0 {
                fewest = fewest.min(budget.max(0) / reserved);
            }
        }
        next = domain.parent_domain_id.as_ref();
    }
    if domains.contains_key(&backend.domain_id) {
        fewest
    } else {
        0
    }
}

/// The pool's runners by machine, as admission counts them against the pool's maximum
/// ([`MANAGED_RUNNER_COUNT`](super::admission::MANAGED_RUNNER_COUNT)): not proved gone yet, or
/// still holding capacity. Binds the pool.
const RUNNERS_BY_MACHINE: &str = "SELECT p.host_id,COUNT(*) FROM workload_placements p
   CROSS JOIN workload_intents i ON i.id=p.intent_id
  WHERE p.id IN (
          SELECT u.id FROM workload_placements u INDEXED BY workload_placements_unsettled_idx
           WHERE u.local_absence_proven_at IS NULL OR u.delayed_starts_excluded_at IS NULL
          UNION
          SELECT a.placement_id FROM capacity_allocations a INDEXED BY capacity_allocations_held_idx
           WHERE a.state != 'released')
    AND i.pool_id=? AND i.kind='ci_runner'
  GROUP BY p.host_id";

/// How many runners the pool has that take no place of `machines`: those on a machine that
/// drains, is paused or is no longer the pool's, and those an active one has beyond its places
/// since its budget fell. They count against the pool's maximum until they end.
pub async fn runners_without_place(
    connection: &mut SqliteConnection,
    pool_id: &str,
    machines: &[MachinePlaces],
) -> Result<i64, FleetError> {
    let runners: Vec<(String, i64)> = sqlx::query_as(RUNNERS_BY_MACHINE)
        .bind(pool_id)
        .fetch_all(connection)
        .await?;
    Ok(runners
        .iter()
        .map(|(host, count)| {
            let places = machines
                .iter()
                .find(|machine| machine.host_id == *host)
                .map_or(0, |machine| machine.places);
            (count - places).max(0)
        })
        .sum())
}

/// The places a pool's runners keep while GitHub gives no answer about them (#448).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, FromRow)]
pub struct UnansweredPlaces {
    pub places: i64,
    /// The earliest mark of these runners, in milliseconds; `None` without one.
    pub since: Option<i64>,
}

/// How many of the pool's runners keep a place GitHub gives no answer about, and since when
/// ([`keeps_an_unanswered_place!`](crate::keeps_an_unanswered_place)). Each holds one place,
/// however many resource domains it draws on.
pub async fn unanswered_places(
    executor: impl SqliteExecutor<'_>,
    pool_id: &str,
) -> Result<UnansweredPlaces, FleetError> {
    Ok(sqlx::query_as(concat!(
        "SELECT COUNT(*) AS places,MIN(",
        crate::github_gives_no_answer_since!("r"),
        ") AS since FROM runners r WHERE r.pool_id=? AND ",
        crate::keeps_an_unanswered_place!("r")
    ))
    .bind(pool_id)
    .fetch_one(executor)
    .await?)
}

/// The limit the pool's machines give it now, for a pool that keeps `min` runners: never below
/// that, nor below one, since a pool's counts must stay in order while all its machines are away.
pub async fn current_limit(
    connection: &mut SqliteConnection,
    pool_id: &str,
    min: i64,
) -> Result<i64, FleetError> {
    let machines = machine_places(connection, pool_id).await?;
    let without_place = runners_without_place(connection, pool_id, &machines).await?;
    Ok(machines
        .iter()
        .map(|machine| machine.places)
        .fold(without_place, i64::saturating_add)
        .min(MAX_AUTOMATIC)
        .max(min)
        .max(1))
}

/// Switches the pool's automatic limit, for all its current platforms. Raises no revision: the
/// requests that wait name the revision they were made for, and it changes no runner. Returns
/// whether the pool has a fleet platform to keep the setting.
pub async fn set_automatic(
    connection: &mut SqliteConnection,
    pool_id: &str,
    automatic: bool,
    now: i64,
) -> Result<bool, FleetError> {
    sqlx::query(
        "UPDATE pool_execution_profiles SET updated_at=?1,
           config_json=CASE WHEN ?2 THEN json_set(config_json,'$.automatic_limit',json('true'))
                            ELSE json_remove(config_json,'$.automatic_limit') END
         WHERE pool_id=?3 AND archived_at IS NULL
           AND COALESCE(json_extract(config_json,'$.automatic_limit'),0) IS NOT ?2",
    )
    .bind(now)
    .bind(automatic)
    .bind(pool_id)
    .execute(&mut *connection)
    .await?;
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pool_execution_profiles
                         WHERE pool_id=? AND archived_at IS NULL AND enabled=1)",
    )
    .bind(pool_id)
    .fetch_one(&mut *connection)
    .await?)
}

/// Brings the limit of every pool that sets it itself up to date, and returns how many changed.
/// A pool whose fleet platforms are off keeps its number. The desired count stays, also above the
/// limit: it is what is wanted once the machines are back, and whoever uses it keeps within the
/// limit.
pub async fn refresh(pool: &SqlitePool) -> Result<usize, FleetError> {
    let pools: Vec<(String, String, i64, i64)> = sqlx::query_as(concat!(
        "SELECT p.id,p.name,p.min_count,p.max_count FROM runner_pools p
          WHERE p.state!='deleting' AND ",
        limit_is_automatic!("p.id"),
        " AND EXISTS (SELECT 1 FROM pool_execution_profiles running
                       WHERE running.pool_id=p.id AND running.archived_at IS NULL AND running.enabled=1)"
    ))
    .fetch_all(pool)
    .await?;
    let mut changed = 0;
    for (id, name, min, max) in pools {
        let mut connection = pool.acquire().await?;
        if current_limit(&mut connection, &id, min).await? == max {
            continue;
        }
        drop(connection);
        // Counted again under the write lock: a machine that changed meanwhile has its own
        // refresh, and the older count must not be written over that one's.
        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
        let limit = current_limit(&mut tx, &id, min).await?;
        // Not over a number someone has set meanwhile, nor on a pool made fixed.
        let saved = sqlx::query(concat!(
            "UPDATE runner_pools SET max_count=?1,updated_at=?2
              WHERE id=?3 AND min_count=?4 AND max_count=?5 AND ",
            limit_is_automatic!("runner_pools.id")
        ))
        .bind(limit)
        .bind(crate::now_millis())
        .bind(&id)
        .bind(min)
        .bind(max)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        if saved.rows_affected() > 0 && limit != max {
            changed += 1;
            tracing::info!(pool_id = %id, pool = %name, from = max, to = limit, "the pool's automatic limit follows its machines");
        }
    }
    Ok(changed)
}

/// [`refresh`] after a change that is saved already: a failure is logged, and the next pass
/// does it.
pub async fn refresh_after_a_change(pool: &SqlitePool) {
    if let Err(error) = refresh(pool).await {
        tracing::warn!(error = ?error, "could not bring the pools' automatic limits up to date; the next pass does");
    }
}
