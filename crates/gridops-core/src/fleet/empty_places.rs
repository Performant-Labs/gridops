//! Places that stand empty on a pool's machines while its jobs wait (#461), and why.
//!
//! Read from the budgets and the allocations' own times, so nothing has to be stored for it.

use sqlx::{FromRow, SqlitePool};
use std::collections::{BTreeSet, HashMap};

use super::{
    FleetError, admission,
    limits::{self, Backend, Domain},
};

/// A place counts as standing empty once it has been free, with a job waiting, for this long.
pub const EMPTY_FOR_MILLIS: i64 = 2 * 60_000;
/// How far back the start is looked for.
const LOOK_BACK_MILLIS: i64 = 60 * 60_000;
/// Heartbeats bring samples every 15 seconds: a longer gap than this, and the machine was away.
const AWAY_MILLIS: i64 = 2 * 60_000;
/// The heartbeat and inventory a machine needs for new work, as admission asks for them.
const HEARTBEAT_MILLIS: i64 = 45_000;

/// Why places stay empty.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Cause {
    /// The pool runs, or is about to run, as many runners as its maximum allows.
    LimitTooLow,
    /// None of the others holds; the places are not filled fast enough.
    SlowRefill,
    /// New runners are paused for all pools in the settings.
    ProvisioningPaused,
    /// The machine is paused, draining or in maintenance: someone took it out.
    NotActive,
    NoHeartbeat,
    UnconfirmedRunner,
    FailedStarts,
    /// Under pressure, quarantined, out of date, or its runtime isn't ready.
    NotReady,
}

/// A machine with places that stand empty.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EmptyPlaces {
    pub host_id: String,
    pub name: String,
    /// How many were empty all through the last [`EMPTY_FOR_MILLIS`].
    pub places: i64,
    /// Since when at least one was, at most an hour ago; not before the oldest waiting job
    /// without a runner on its way, the last change someone made to the pool or its machines,
    /// or the machine's return.
    pub since: i64,
    pub cause: Cause,
}

#[derive(FromRow)]
struct Allocation {
    host_id: String,
    domain_id: String,
    cpu_millis: i64,
    memory_mib: i64,
    disk_bytes: i64,
    created_at: i64,
    released_at: Option<i64>,
}

#[derive(FromRow)]
struct Machine {
    lifecycle_state: String,
    heartbeat: bool,
    unconfirmed: bool,
    usable: bool,
}

/// The pool's machines whose places stand empty at `now`, by name. `waiting` is when each job
/// that lacks only a runner began to wait. The oldest of them get the runners that are on their
/// way; places are needed for the others.
pub async fn empty_places(
    pool: &SqlitePool,
    pool_id: &str,
    waiting: &[i64],
    now: i64,
) -> Result<Vec<EmptyPlaces>, FleetError> {
    let mut waiting = waiting.to_vec();
    waiting.sort_unstable();
    if waiting
        .first()
        .is_none_or(|oldest| *oldest > now - EMPTY_FOR_MILLIS)
    {
        return Ok(Vec::new());
    }
    // One moment for all of it: a place given away meanwhile must not look empty.
    let mut tx = pool.begin().await?;
    let coming = usize::try_from(runners_on_their_way(&mut tx, pool_id).await?).unwrap_or(0);
    let Some(&waiting_since) = waiting.get(coming) else {
        return Ok(Vec::new());
    };
    let backends = limits::backends(&mut tx, pool_id, false).await?;
    let mut since = waiting_since
        .max(now - LOOK_BACK_MILLIS)
        .max(last_change(&mut tx, pool_id, &backends).await?);
    since = since.min(now);
    if since > now - EMPTY_FOR_MILLIS {
        return Ok(Vec::new());
    }
    let allocations: Vec<Allocation> = sqlx::query_as(
        "SELECT host_id,domain_id,cpu_millis,memory_mib,disk_bytes,created_at,released_at
           FROM capacity_allocations INDEXED BY capacity_allocations_held_idx WHERE state!='released'
         UNION ALL
         SELECT a.host_id,a.domain_id,a.cpu_millis,a.memory_mib,a.disk_bytes,a.created_at,a.released_at
           FROM workload_placements w INDEXED BY workload_placements_state_idx
           CROSS JOIN capacity_allocations a ON a.placement_id=w.id
          WHERE w.state IN ('stopped','cleaned','retryable','failed','uncertain') AND w.updated_at>?1
            AND a.released_at>?1",
    )
    .bind(since)
    .fetch_all(&mut *tx)
    .await?;

    let mut found = Vec::new();
    for group in backends.chunk_by(|left, right| left.host_id == right.host_id) {
        let host_id = &group[0].host_id;
        let domains = limits::domains(&mut tx, host_id).await?;
        let held: Vec<&Allocation> = allocations
            .iter()
            .filter(|allocation| allocation.host_id == *host_id)
            .collect();
        let cause = machine_cause(&mut tx, group, now).await?;
        let mut from = since;
        if cause == Cause::SlowRefill {
            from = from.max(here_since(&mut tx, host_id, since, now).await?);
        }
        let Some((places, since)) = stood_empty(group, &domains, &held, from, now) else {
            continue;
        };
        found.push(EmptyPlaces {
            host_id: host_id.clone(),
            name: group[0].name.clone(),
            places,
            since,
            cause,
        });
    }

    // Each machine prepares one runner at a time, so a pool about to reach its maximum is short
    // of it by up to one runner per machine.
    let open = found
        .iter()
        .filter(|empty| empty.cause == Cause::SlowRefill);
    let (machines, places) = open.fold((0, 0), |(machines, places), empty| {
        (machines + 1, places + empty.places)
    });
    if places > 0 {
        let max: i64 = sqlx::query_scalar("SELECT max_count FROM runner_pools WHERE id=?")
            .bind(pool_id)
            .fetch_one(&mut *tx)
            .await?;
        let room = max - admission::pool_runner_count(&mut tx, pool_id).await?;
        let cause =
            if admission::pool_refusal(&mut tx, pool_id).await? == Some("provisioning_paused") {
                Cause::ProvisioningPaused
            } else if room <= 0 || (room <= machines && room < places) {
                Cause::LimitTooLow
            } else {
                Cause::SlowRefill
            };
        for empty in &mut found {
            if empty.cause == Cause::SlowRefill {
                empty.cause = cause;
            }
        }
    }
    Ok(found)
}

/// The pool's runners that have no job yet: being started, or just ready for one. Not one that
/// still waits for a machine: that is what the empty places are for. Nor a single-use runner
/// that has had its job and is about to go, or one nobody knows the state of. A placement has
/// its runner's id only from the start on, but its workload is the runner from the beginning.
async fn runners_on_their_way(
    tx: &mut sqlx::SqliteConnection,
    pool_id: &str,
) -> Result<i64, FleetError> {
    Ok(sqlx::query_scalar(
        "SELECT (SELECT COUNT(*) FROM workload_placements w INDEXED BY workload_placements_state_idx
                  CROSS JOIN workload_intents i ON i.id=w.intent_id
                  WHERE w.state IN ('reserved','preparing','registering','starting')
                    AND i.pool_id=?1 AND i.kind='ci_runner')
              + (SELECT COUNT(*) FROM runners r
                  WHERE r.pool_id=?1 AND r.deleted_at IS NULL AND r.status IN ('starting','online','idle')
                    AND NOT (r.ephemeral=1 AND r.last_job_id IS NOT NULL)
                    AND NOT EXISTS (SELECT 1 FROM workload_intents i WHERE i.workload_id=r.id AND i.status='queued')
                    AND NOT EXISTS (SELECT 1 FROM workload_placements w WHERE w.workload_id=r.id
                                     AND w.state IN ('reserved','preparing','registering','starting','uncertain')))",
    )
    .bind(pool_id)
    .fetch_one(tx)
    .await?)
}

/// Since when the machine has been here without a gap, not before `from`: its places before a
/// time away could not have been filled.
async fn here_since(
    tx: &mut sqlx::SqliteConnection,
    host_id: &str,
    from: i64,
    now: i64,
) -> Result<i64, FleetError> {
    let samples: Vec<i64> = sqlx::query_scalar(
        // By the server's clock: a machine's own may be wrong.
        "SELECT received_at FROM host_samples
          WHERE host_id=? AND received_at>=? AND received_at<=? ORDER BY received_at DESC",
    )
    .bind(host_id)
    .bind(from)
    .bind(now)
    .fetch_all(tx)
    .await?;
    Ok(without_a_gap(&samples, from, now))
}

/// The start of the samples, newest first, that follow each other up to `now`.
fn without_a_gap(samples: &[i64], from: i64, now: i64) -> i64 {
    let mut here = now;
    for sample in samples {
        if here - sample > AWAY_MILLIS {
            return here;
        }
        here = *sample;
    }
    if here - from > AWAY_MILLIS {
        here
    } else {
        from
    }
}

/// When someone last changed the pool, or one of its machines in a way that moves its places.
/// Before it, other numbers held, so nothing can be said about the time before.
async fn last_change(
    tx: &mut sqlx::SqliteConnection,
    pool_id: &str,
    backends: &[Backend],
) -> Result<i64, FleetError> {
    let mut last: i64 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(created_at),0) FROM audit_events
          WHERE target_type='runner_pool' AND target_id=?
            AND action IN ('runner_pool.updated','runner_pool.resumed','runner_pool.provisioning_retried',
                           'fleet.pool.capacity_saved','fleet.pool.profile_saved')",
    )
    .bind(pool_id)
    .fetch_one(&mut *tx)
    .await?;
    // New runners were paused until then, or someone saved the settings.
    let resumed: Option<i64> = sqlx::query_scalar(
        "SELECT updated_at FROM settings WHERE key='provisioningPaused' AND value='false'",
    )
    .fetch_optional(&mut *tx)
    .await?;
    last = last.max(resumed.unwrap_or_default());
    let hosts: BTreeSet<&str> = backends
        .iter()
        .map(|backend| backend.host_id.as_str())
        .collect();
    for host in hosts {
        let changed: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(created_at),0) FROM fleet_events
              WHERE host_id=? AND kind IN ('fleet.host.budget_changed','fleet.host.lifecycle_changed',
                                           'fleet.backend.enabled_changed','fleet.grant.changed')",
        )
        .bind(host)
        .fetch_one(&mut *tx)
        .await?;
        last = last.max(changed);
    }
    Ok(last)
}

/// How many of the machine's places were free all through the last [`EMPTY_FOR_MILLIS`], and
/// since when at least one was, not before `from`.
fn stood_empty(
    backends: &[Backend],
    domains: &HashMap<String, Domain>,
    held: &[&Allocation],
    from: i64,
    now: i64,
) -> Option<(i64, i64)> {
    // Free places change only when an allocation begins or ends.
    let mut moments: BTreeSet<i64> = held
        .iter()
        .flat_map(|allocation| [Some(allocation.created_at), allocation.released_at])
        .flatten()
        .filter(|at| (from..=now).contains(at))
        .collect();
    moments.insert(from);
    let mut fewest = i64::MAX;
    let mut since = None;
    let mut until = now;
    for at in moments.into_iter().rev() {
        let free = free_places(backends, domains, held, at);
        if free < 1 {
            break;
        }
        if until > now - EMPTY_FOR_MILLIS || since.is_none() {
            fewest = fewest.min(free);
        }
        since = Some(at);
        until = at;
    }
    since
        .filter(|since| *since <= now - EMPTY_FOR_MILLIS)
        .map(|since| (fewest, since))
}

/// The runners that still fit beside what was held at `at`, of the platform with the most room.
fn free_places(
    backends: &[Backend],
    domains: &HashMap<String, Domain>,
    held: &[&Allocation],
    at: i64,
) -> i64 {
    let mut left = domains.clone();
    for allocation in held {
        if allocation.created_at <= at && allocation.released_at.is_none_or(|end| end > at) {
            if let Some(domain) = left.get_mut(&allocation.domain_id) {
                domain.cpu_millis -= allocation.cpu_millis;
                domain.memory_mib -= allocation.memory_mib;
                domain.disk_bytes -= allocation.disk_bytes;
            }
        }
    }
    backends
        .iter()
        .map(|backend| limits::places(&left, backend))
        .max()
        .unwrap_or(0)
}

/// What keeps the machine itself from taking runners, or [`Cause::SlowRefill`] when nothing does.
async fn machine_cause(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    backends: &[Backend],
    now: i64,
) -> Result<Cause, FleetError> {
    let host_id = &backends[0].host_id;
    let machine: Machine = sqlx::query_as(concat!(
        "SELECT h.lifecycle_state,
                COALESCE(h.last_heartbeat_at>?2,0) AS heartbeat,
                NOT ",
        crate::fleet_host_takes_new_work!("h"),
        " AS unconfirmed,
                h.integrity_state='verified' AND h.pressure_state='normal'
                  AND COALESCE(h.last_inventory_at>?2,0)
                  AND COALESCE(h.authority_expires_at>?3,0) AS usable
           FROM fleet_hosts h WHERE h.id=?1"
    ))
    .bind(host_id)
    .bind(now - HEARTBEAT_MILLIS)
    .bind(now)
    .fetch_one(&mut **tx)
    .await?;
    Ok(if machine.lifecycle_state != "active" {
        Cause::NotActive
    } else if !machine.heartbeat {
        Cause::NoHeartbeat
    } else if machine.unconfirmed {
        Cause::UnconfirmedRunner
    } else if super::start_health::start_gate(tx, host_id, now)
        .await?
        .is_some()
    {
        Cause::FailedStarts
    } else if !machine.usable || backends.iter().all(|backend| !backend.ready) {
        Cause::NotReady
    } else {
        Cause::SlowRefill
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 10_000_000;
    const MINUTE: i64 = 60_000;

    fn machine(places: i64) -> (Vec<Backend>, HashMap<String, Domain>) {
        let backend = Backend {
            host_id: "one".into(),
            name: "one".into(),
            domain_id: "child".into(),
            cpu_millis: 1000,
            memory_mib: 1024,
            disk_bytes: 0,
            ready: true,
        };
        let domain = |id: &str, parent: Option<&str>, places: i64| Domain {
            id: id.into(),
            parent_domain_id: parent.map(Into::into),
            cpu_millis: places * 1000,
            memory_mib: 1_000_000,
            disk_bytes: 0,
        };
        let domains = [
            domain("child", Some("root"), 50),
            domain("root", None, places),
        ]
        .into_iter()
        .map(|domain| (domain.id.clone(), domain))
        .collect();
        (vec![backend], domains)
    }

    /// Runners on the machine, each from and until so many minutes ago.
    fn stood(places: i64, runners: &[(i64, Option<i64>)], from: i64) -> Option<(i64, i64)> {
        let (backends, domains) = machine(places);
        let held: Vec<Allocation> = runners
            .iter()
            .flat_map(|(start, end)| {
                ["child", "root"].map(|domain| Allocation {
                    host_id: "one".into(),
                    domain_id: domain.into(),
                    cpu_millis: 1000,
                    memory_mib: 1024,
                    disk_bytes: 0,
                    created_at: NOW - start * MINUTE,
                    released_at: end.map(|end| NOW - end * MINUTE),
                })
            })
            .collect();
        let held: Vec<&Allocation> = held.iter().collect();
        stood_empty(&backends, &domains, &held, NOW - from * MINUTE, NOW)
            .map(|(places, since)| (places, (NOW - since) / MINUTE))
    }

    #[test]
    fn a_place_counts_once_it_was_free_for_two_minutes() {
        let long = (90, None);
        assert_eq!(stood(2, &[long, long], 60), None, "all taken");
        assert_eq!(
            stood(3, &[long, long], 60),
            Some((1, 60)),
            "one free all the time"
        );
        assert_eq!(
            stood(3, &[long, long], 1),
            None,
            "looked at for one minute only"
        );
        assert_eq!(
            stood(3, &[long, long, (90, Some(5))], 60),
            Some((1, 5)),
            "freed 5 minutes ago"
        );
        assert_eq!(
            stood(3, &[long, long, (90, Some(1))], 60),
            None,
            "freed a minute ago"
        );
        assert_eq!(
            stood(3, &[long, long, (1, None)], 60),
            None,
            "filled a minute ago"
        );
    }

    #[test]
    fn a_machine_counts_from_its_return() {
        let from = NOW - 30 * MINUTE;
        let samples =
            |minutes: &[i64]| -> Vec<i64> { minutes.iter().map(|at| NOW - at * MINUTE).collect() };
        let here = |minutes: &[i64]| (NOW - without_a_gap(&samples(minutes), from, NOW)) / MINUTE;
        let always: Vec<i64> = (0..30).collect();
        assert_eq!(here(&always), 30, "never away");
        assert_eq!(here(&[0, 1, 2, 3, 13, 14]), 3, "away for ten minutes");
        assert_eq!(here(&[0, 1]), 1, "seen for a minute");
        assert_eq!(here(&[]), 0, "no sample");
    }

    #[test]
    fn a_place_that_moves_from_runner_to_runner_still_stands_empty() {
        let long = (90, None);
        // Three places. One runner ends as another starts: there is always one place free,
        // never the same one.
        let runners = [long, (90, Some(10)), (10, Some(4)), (4, None)];
        assert_eq!(stood(3, &runners, 60), Some((1, 60)));
        // All three were taken 6 to 5 minutes ago.
        let runners = [long, (90, None), (6, Some(5))];
        assert_eq!(stood(3, &runners, 60), Some((1, 5)));
        // Two were free, then one: what was empty all through the last two minutes counts.
        assert_eq!(stood(3, &[long, (1, None)], 60), Some((1, 60)));
        assert_eq!(stood(3, &[long, (30, Some(3))], 60), Some((2, 60)));
    }
}
