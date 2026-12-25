//! One freed place costs one warm runner (#437). An idle runner of a machine that is
//! given up for a waiting job is noted here, and its room counts for the start
//! requests that wait with a job behind them, until admission had the chance to give
//! it out: a job costs another warm runner only if the room that is free or on its way
//! doesn't hold its request as well as those of the other jobs. A request that needs
//! more room than one runner frees costs as many as it needs, and room that something
//! else took no longer counts.
//!
//! Which request a runner went for is not noted: a pool makes new ones all the time,
//! and any of them may be the one a job waits for.
//!
//! Only runners given up for a job count. The places of runners whose jobs have ended
//! come back all the time on a busy machine.
//!
//! Kept in memory only: after a restart a job may cost one runner more.

use std::{
    collections::{HashMap, HashSet},
    sync::{Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use gridops_core::fleet::warm_runner::QueuedRequest;
use tokio::time::Instant;

use super::{Reconciler, Result};

/// A place that takes longer to come back no longer counts. Usually it takes less
/// than a minute.
const HOLD: Duration = Duration::from_mins(5);

#[derive(Clone, Debug)]
struct GivenUp {
    runner: String,
    pool: String,
    machine: String,
    since: Instant,
}

/// The runners given up for a job, shared by every pass of this process.
#[derive(Debug, Default)]
pub(super) struct GivenUpRunners(Mutex<Noted>);

#[derive(Debug, Default)]
struct Noted {
    runners: Vec<GivenUp>,
    /// Goes up with each runner noted: what was worked out before no longer holds.
    count: u64,
}

impl GivenUpRunners {
    fn noted(&self) -> MutexGuard<'_, Noted> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn all(&self) -> (Vec<GivenUp>, u64) {
        let mut noted = self.noted();
        noted
            .runners
            .retain(|given_up| given_up.since.elapsed() < HOLD);
        (noted.runners.clone(), noted.count)
    }

    /// Notes that `runner` of `pool` on `machine` goes for a job that has no place
    /// coming as of `count` ([`Coming::count`]). Not if another pass noted one since:
    /// that may be for the same job.
    pub(super) fn note(&self, runner: &str, pool: &str, machine: &str, count: u64) -> bool {
        let mut noted = self.noted();
        if noted.count != count {
            return false;
        }
        noted.count += 1;
        noted.runners.push(GivenUp {
            runner: runner.to_owned(),
            pool: pool.to_owned(),
            machine: machine.to_owned(),
            since: Instant::now(),
        });
        true
    }

    /// `runner` stays after all, or its place has been given out.
    pub(super) fn forget(&self, runner: &str) {
        self.noted()
            .runners
            .retain(|given_up| given_up.runner != runner);
    }
}

/// The runners whose places have come free. Asked before admission gives out the room
/// of the machines: after that they are forgotten.
pub(super) async fn free_again(app: &Reconciler) -> Result<Vec<String>> {
    let (all, _) = app.sightings.given_up.all();
    if all.is_empty() {
        return Ok(Vec::new());
    }
    let runners: Vec<&str> = all
        .iter()
        .map(|given_up| given_up.runner.as_str())
        .collect();
    Ok(sqlx::query_scalar(
        "SELECT given_up.value FROM json_each(?) given_up
          WHERE NOT EXISTS (SELECT 1 FROM runners r WHERE r.id=given_up.value AND r.deleted_at IS NULL)
            AND NOT EXISTS (SELECT 1 FROM workload_placements p WHERE p.workload_id=given_up.value
                   AND (p.local_absence_proven_at IS NULL OR p.delayed_starts_excluded_at IS NULL
                        OR EXISTS (SELECT 1 FROM capacity_allocations room
                                    WHERE room.placement_id=p.id AND room.state!='released')))",
    )
    .bind(serde_json::to_string(&runners)?)
    .fetch_all(&app.database)
    .await?)
}

/// What is left in each resource domain of machine `?2` that one of the runners `?1` (a
/// JSON array) was in, once they all are gone. Starts from those runners, and reads only
/// what is held: a machine keeps all placements it ever had.
pub(super) const LEFT_ON_THE_MACHINE: &str =
    "WITH gone AS (SELECT p.id FROM json_each(?1) given_up
                     CROSS JOIN workload_placements p ON p.workload_id=given_up.value AND +p.host_id=?2)
     SELECT domain.cpu_millis-COALESCE(SUM(held.cpu_millis),0),
            domain.memory_mib-COALESCE(SUM(held.memory_mib),0),
            domain.disk_bytes-COALESCE(SUM(held.disk_bytes),0)
       FROM host_resource_domains domain
       LEFT JOIN capacity_allocations held ON held.domain_id=domain.id AND held.host_id=domain.host_id
             AND held.state IN ('reserved','committed','releasing','uncertain')
             AND held.placement_id NOT IN (SELECT id FROM gone)
      WHERE domain.host_id=?2
        AND domain.id IN (SELECT room.domain_id FROM gone
                           CROSS JOIN capacity_allocations room ON room.placement_id=gone.id)
      GROUP BY domain.id";

/// CPU, memory and disk.
type Amount = [i64; 3];

/// What the runners that were given up leave behind, as [`Coming::holds`] gives it out.
#[derive(Debug, Default)]
pub(super) struct Coming {
    /// Of each machine a runner was given up on, for each of its resource domains
    /// that runner was in: what is left once they all are gone.
    machines: Vec<(String, Vec<Amount>)>,
    /// How many runners of each pool were given up.
    places: HashMap<String, usize>,
    /// For [`GivenUpRunners::note`].
    pub(super) count: u64,
}

impl Coming {
    pub(super) async fn load(app: &Reconciler) -> Result<Self> {
        let (all, count) = app.sightings.given_up.all();
        let mut coming = Self {
            count,
            ..Self::default()
        };
        let mut machines = Vec::<(String, Vec<&str>)>::new();
        for given_up in &all {
            *coming.places.entry(given_up.pool.clone()).or_default() += 1;
            match machines
                .iter_mut()
                .find(|(machine, _)| *machine == given_up.machine)
            {
                Some((_, runners)) => runners.push(&given_up.runner),
                None => machines.push((given_up.machine.clone(), vec![&given_up.runner])),
            }
        }
        for (machine, runners) in machines {
            let left: Vec<(i64, i64, i64)> = sqlx::query_as(LEFT_ON_THE_MACHINE)
                .bind(serde_json::to_string(&runners)?)
                .bind(&machine)
                .fetch_all(&app.database)
                .await?;
            let left = left
                .into_iter()
                .map(|(cpu, memory, disk)| [cpu, memory, disk])
                .collect();
            coming.machines.push((machine, left));
        }
        Ok(coming)
    }

    /// Whether a runner was given up on `machine`.
    pub(super) fn is_on(&self, machine: &str) -> bool {
        self.machines.iter().any(|(id, _)| id == machine)
    }

    /// The machines a runner was given up on.
    pub(super) fn machines(&self) -> Vec<String> {
        self.machines
            .iter()
            .map(|(machine, _)| machine.clone())
            .collect()
    }

    /// Which of `requests`, those with a job behind them that `machine` could take,
    /// get a place that is free or on its way there, besides those in `served`. One
    /// that waits since its own pool is full needs the place of a runner of that pool as
    /// well as the room. A request has to fit into every domain the runners were in: a
    /// machine reports only one today.
    pub(super) fn holds<'a>(
        &mut self,
        machine: &str,
        requests: impl Iterator<Item = &'a QueuedRequest>,
        served: &mut HashSet<String>,
    ) {
        let Some((_, left)) = self.machines.iter_mut().find(|(id, _)| id == machine) else {
            return;
        };
        for request in requests {
            if served.contains(&request.id) {
                continue;
            }
            let needs = [request.cpu_millis, request.memory_mib, request.disk_bytes];
            let mut gets_it = !left.is_empty()
                && left
                    .iter()
                    .all(|domain| domain.iter().zip(needs).all(|(left, needs)| *left >= needs));
            if gets_it && request.waits_for_its_pool() {
                match self.places.get_mut(&request.pool_id) {
                    Some(places) if *places > 0 => *places -= 1,
                    _ => gets_it = false,
                }
            }
            if gets_it {
                served.insert(request.id.clone());
                for domain in &mut *left {
                    for (left, needs) in domain.iter_mut().zip(needs) {
                        *left -= needs;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(id: &str, pool: &str, cpu_millis: i64, pool_is_full: bool) -> QueuedRequest {
        QueuedRequest {
            id: id.to_owned(),
            runner: format!("runner-{id}"),
            pool_id: pool.to_owned(),
            queue_scale_factor: 1,
            reason: pool_is_full.then(|| "pool_capacity_exhausted".to_owned()),
            cpu_millis,
            memory_mib: 1,
            disk_bytes: 0,
        }
    }

    /// Two passes find that a job has no place coming. Only the first gives up a runner.
    #[test]
    fn of_two_passes_only_one_gives_up_a_runner_for_a_job() {
        let given_up = GivenUpRunners::default();
        let (_, count) = given_up.all();
        assert!(given_up.note("first", "pool", "machine", count));
        assert!(!given_up.note("second", "pool", "machine", count));
        let (all, count) = given_up.all();
        assert_eq!(all.len(), 1);
        assert!(given_up.note("second", "pool", "machine", count));
        // Also when the first one stays after all meanwhile.
        let (_, count) = given_up.all();
        assert!(given_up.note("third", "pool", "machine", count));
        given_up.forget("third");
        assert!(!given_up.note("fourth", "pool", "machine", count));
    }

    /// Which requests get the room of `cpu` that runners of the pools in `places` leave.
    #[test]
    fn a_request_of_a_full_pool_needs_a_place_and_room() {
        let full = |id| request(id, "a", 1000, true);
        let other = || request("other", "b", 1000, false);
        for (what, cpu, places, requests, expected) in [
            ("one of its pool went", 1000, 1, vec![full("1")], vec!["1"]),
            ("none of its pool went", 1000, 0, vec![full("1")], vec![]),
            ("its room was taken", 0, 1, vec![full("1")], vec![]),
            (
                "the room is not for another pool's too",
                1000,
                1,
                vec![full("1"), other()],
                vec!["1"],
            ),
            (
                "one place for two of its pool",
                2000,
                1,
                vec![full("1"), full("2"), other()],
                vec!["1", "other"],
            ),
        ] {
            let mut coming = Coming {
                machines: vec![("machine".to_owned(), vec![[cpu, 100, 0]])],
                places: HashMap::from([("a".to_owned(), places)]),
                count: 0,
            };
            let mut served = HashSet::new();
            coming.holds("elsewhere", requests.iter(), &mut served);
            assert!(served.is_empty(), "{what}: on another machine");
            coming.holds("machine", requests.iter(), &mut served);
            let mut served: Vec<_> = served.into_iter().collect();
            served.sort_unstable();
            assert_eq!(served, expected, "{what}");
        }
    }
}
