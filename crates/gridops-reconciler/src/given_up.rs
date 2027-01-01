//! One freed place costs one warm runner (#437). An idle runner of a machine that is
//! given up for a waiting job is noted here, and its room counts for the start
//! requests that wait with a job behind them, until admission had the chance to give
//! it out: a job costs another warm runner only if the room that is free or on its way
//! doesn't hold its request as well as those of the other jobs. Room that something else
//! took no longer counts. A request that needs more room than one runner frees costs a
//! runner in each pass until it fits, as it did before #437: places come back one at a
//! time, and smaller requests may take each of them first, until the request's platform has
//! waited an hour and admission holds a machine for it (#477, `fleet::admission::hold`).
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

use gridops_core::fleet::warm_runner::{InLine, QueuedRequest};
use sqlx::SqliteConnection;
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

    /// What counts now.
    pub(super) fn snapshot(&self) -> Snapshot {
        let (runners, count) = self.all();
        Snapshot { runners, count }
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

/// The runners given up as of one moment. The machines, their room and the count have to
/// come from the same one: a runner noted in between would go unseen.
pub(super) struct Snapshot {
    runners: Vec<GivenUp>,
    count: u64,
}

impl Snapshot {
    pub(super) const fn is_empty(&self) -> bool {
        self.runners.is_empty()
    }

    /// For [`GivenUpRunners::note`].
    pub(super) const fn count(&self) -> u64 {
        self.count
    }

    /// The machines a runner was given up on.
    pub(super) fn machines(&self) -> Vec<String> {
        let mut machines: Vec<_> = self.runners.iter().map(|it| it.machine.clone()).collect();
        machines.sort_unstable();
        machines.dedup();
        machines
    }

    /// The runners, as a JSON array.
    pub(super) fn runners(&self) -> Result<String> {
        let runners: Vec<&str> = self.runners.iter().map(|it| it.runner.as_str()).collect();
        Ok(serde_json::to_string(&runners)?)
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

/// A request in its turn, with the machines that could take it, by index, and how many of
/// its own pool come before it.
type InTurn<'a> = (&'a Waiting, Vec<usize>, usize);

/// What the runners that were given up leave behind, as [`Coming::without_a_place`] counts it.
#[derive(Debug, Default)]
pub(super) struct Coming {
    /// Of each machine a runner was given up on, for each of its resource domains
    /// that runner was in: what is left once they all are gone.
    machines: Vec<(String, Vec<Amount>)>,
    /// The same for each of those runners, once it alone is gone.
    one_by_one: Vec<(String, Vec<Vec<Amount>>)>,
    /// How many runners of each pool were given up.
    places: HashMap<String, usize>,
}

impl Coming {
    pub(super) async fn load(
        given_up: &Snapshot,
        connection: &mut SqliteConnection,
    ) -> Result<Self> {
        let mut coming = Self::default();
        let mut machines = Vec::<(String, Vec<&str>)>::new();
        for given_up in &given_up.runners {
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
            let left = left_without(&runners, &machine, connection).await?;
            let mut each = Vec::with_capacity(runners.len());
            for runner in &runners {
                each.push(left_without(&[*runner], &machine, connection).await?);
            }
            coming.one_by_one.push((machine.clone(), each));
            coming.machines.push((machine, left));
        }
        Ok(coming)
    }

    /// How many single runners were given up on `machine` whose place, with what is free
    /// beside it, holds `needs`.
    fn places_that_hold(&self, machine: &str, needs: Amount) -> usize {
        self.one_by_one
            .iter()
            .filter(|(id, _)| id == machine)
            .flat_map(|(_, each)| each)
            .filter(|left| !left.is_empty() && left.iter().all(|domain| holds(domain, needs)))
            .count()
    }

    /// Whether `asked` gets the place of a single runner, though each of `ahead` that fits
    /// one on its machines takes one: there is one more that holds it, or one that holds
    /// them all.
    fn has_a_place_of_its_own(
        &self,
        (asked, on, _): &InTurn<'_>,
        ahead: &[&InTurn<'_>],
        machines: &[(String, Vec<Waiting>)],
    ) -> bool {
        let that_hold = |needs| -> usize {
            on.iter()
                .map(|index| self.places_that_hold(&machines[*index].0, needs))
                .sum()
        };
        // One that no single place there holds takes none of them.
        let there = ahead.iter().filter(|(other, others, _)| {
            others.iter().any(|index| {
                on.contains(index)
                    && self.places_that_hold(&machines[*index].0, needs(&other.request)) > 0
            })
        });
        let mut all = needs(&asked.request);
        let mut before = 0;
        for (other, ..) in there {
            before += 1;
            for (sum, needs) in all.iter_mut().zip(needs(&other.request)) {
                *sum = sum.saturating_add(needs);
            }
        }
        that_hold(needs(&asked.request)) > before || that_hold(all) > 0
    }

    /// Which of the start requests with a job behind them have no place that is free or on
    /// its way on one of `machines`, whose requests these are. `order` is that of admission
    /// ([`warm_runner::admission_order`](gridops_core::fleet::warm_runner::admission_order)).
    ///
    /// One counts as served only if the room holds it as well as the requests admission
    /// tries before it, with a job or without, both when all the room comes back at once
    /// and when it comes one place at a time. Otherwise its job costs a warm runner more.
    /// One that needs the room of several runners never does: a smaller one behind it may
    /// take each place as it comes back, until admission holds a machine for it (#477). While
    /// it does, room on that machine still counts here for the smaller ones, which can't have
    /// it. A request can still wait a few passes longer than for a runner of its own when one
    /// before it whose pool is full gets a place there from a runner that finishes elsewhere,
    /// which is taken to need no room, or when some places come back one at a time and then
    /// several at once.
    pub(super) fn without_a_place(
        &self,
        order: &[InLine],
        machines: &[(String, Vec<Waiting>)],
    ) -> HashSet<String> {
        let mut unserved = self.unserved_in(order, machines);
        unserved.extend(self.unserved_in(&one_at_a_time(order), machines));
        unserved
    }

    /// [`Self::without_a_place`] when admission tries the requests in `order`.
    fn unserved_in(
        &self,
        order: &[InLine],
        machines: &[(String, Vec<Waiting>)],
    ) -> HashSet<String> {
        // How many of its own pool come before a request.
        let mut of_pool = HashMap::<&str, usize>::new();
        let mut waiting = Vec::<InTurn<'_>>::new();
        for InLine {
            id, pool_id: pool, ..
        } in order
        {
            let mut on = Vec::new();
            let mut found = None;
            for (index, (_, requests)) in machines.iter().enumerate() {
                if let Some(it) = requests.iter().find(|it| it.request.id == *id) {
                    on.push(index);
                    found = Some(it);
                }
            }
            let ahead = of_pool.entry(pool).or_default();
            if let Some(it) = found {
                waiting.push((it, on, *ahead));
            }
            *ahead += 1;
        }
        // One of a full pool needs the place of a runner of that pool as well as room.
        let may_go = |(it, _, ahead): &InTurn<'_>| {
            !it.request.waits_for_its_pool()
                || self.places.get(&it.request.pool_id).copied().unwrap_or(0) > *ahead
        };
        let mut unserved = HashSet::new();
        for (at, asked) in waiting.iter().enumerate() {
            if !asked.0.for_a_job {
                continue;
            }
            let left: Vec<(usize, Vec<Amount>)> = asked
                .1
                .iter()
                .filter_map(|index| {
                    let (_, left) = self
                        .machines
                        .iter()
                        .find(|(id, _)| *id == machines[*index].0)?;
                    (!left.is_empty()).then(|| (*index, left.clone()))
                })
                .collect();
            let ahead: Vec<_> = waiting[..at].iter().filter(|other| may_go(other)).collect();
            let fits_behind = |ahead: &[&InTurn<'_>]| {
                let mut left = left.clone();
                for (it, on, _) in ahead {
                    take(&mut left, on, needs(&it.request));
                }
                take(&mut left, &asked.1, needs(&asked.0.request))
            };
            // In their order, and those with the fewest machines first: the others then
            // take what is left, mostly the worst for the one asked about.
            let mut fewest_first = ahead.clone();
            fewest_first.sort_by_key(|(_, on, _)| on.len());
            if !may_go(asked)
                || !self.has_a_place_of_its_own(asked, &ahead, machines)
                || !fits_behind(&ahead)
                || !fits_behind(&fewest_first)
            {
                unserved.insert(asked.0.request.id.clone());
            }
        }
        unserved
    }
}

/// The order in which the requests of `order` get places that come free one at a time:
/// the pools take turns anew for each of them, so the oldest of those that are first in
/// their pools is next.
fn one_at_a_time(order: &[InLine]) -> Vec<InLine> {
    let mut left: Vec<&InLine> = order.iter().collect();
    let mut next = Vec::with_capacity(order.len());
    while !left.is_empty() {
        let mut pools = HashSet::new();
        let first = left
            .iter()
            .enumerate()
            .filter(|(_, it)| pools.insert(&it.pool_id))
            .min_by_key(|(_, it)| (it.rank, it.created_at, &it.id))
            .map_or(0, |(at, _)| at);
        next.push(left.remove(first).clone());
    }
    next
}

/// A start request, and whether a job waits behind it that a place would help.
#[derive(Clone, Debug)]
pub(super) struct Waiting {
    pub(super) request: QueuedRequest,
    pub(super) for_a_job: bool,
}

/// `queued`, the oldest of each pool first, with those that have a job. `with_a_job` are
/// the runners the pools count their jobs for. The jobs go to the first runners of their
/// kind that start, whichever they were counted for, so as many of the first requests of
/// that kind have one.
pub(super) fn waiting(queued: Vec<QueuedRequest>, with_a_job: &HashSet<String>) -> Vec<Waiting> {
    let kind = |request: &QueuedRequest| {
        (
            request.pool_id.clone(),
            request.profile_id.clone(),
            request.target_id.clone(),
            request.for_a_run.then(|| request.id.clone()),
        )
    };
    let mut jobs = HashMap::<_, usize>::new();
    for request in &queued {
        if with_a_job.contains(&request.runner) {
            *jobs.entry(kind(request)).or_default() += 1;
        }
    }
    queued
        .into_iter()
        .map(|request| {
            let mut for_a_job = false;
            if let Some(jobs) = jobs.get_mut(&kind(&request))
                && *jobs > 0
            {
                *jobs -= 1;
                for_a_job = true;
            }
            Waiting {
                for_a_job: for_a_job && !request.waits_for_a_prepare(),
                request,
            }
        })
        .collect()
}

const fn needs(request: &QueuedRequest) -> Amount {
    [request.cpu_millis, request.memory_mib, request.disk_bytes]
}

fn holds(left: &Amount, needs: Amount) -> bool {
    left.iter().zip(needs).all(|(left, needs)| *left >= needs)
}

/// [`LEFT_ON_THE_MACHINE`] without `runners`.
async fn left_without(
    runners: &[&str],
    machine: &str,
    connection: &mut SqliteConnection,
) -> Result<Vec<Amount>> {
    let left: Vec<(i64, i64, i64)> = sqlx::query_as(LEFT_ON_THE_MACHINE)
        .bind(serde_json::to_string(runners)?)
        .bind(machine)
        .fetch_all(connection)
        .await?;
    Ok(left
        .into_iter()
        .map(|(cpu, memory, disk)| [cpu, memory, disk])
        .collect())
}

/// Takes the room for one request from the first machine of `on` that has it. It has to
/// fit into every domain the runners were in: a machine reports only one today.
fn take(left: &mut [(usize, Vec<Amount>)], on: &[usize], needs: Amount) -> bool {
    for (_, domains) in left.iter_mut().filter(|(index, _)| on.contains(index)) {
        if domains.iter().all(|domain| holds(domain, needs)) {
            for (left, needs) in domains
                .iter_mut()
                .flat_map(|domain| domain.iter_mut().zip(needs))
            {
                *left -= needs;
            }
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(id: &str, pool: &str, cpu_millis: i64, pool_is_full: bool) -> QueuedRequest {
        QueuedRequest {
            id: id.to_owned(),
            runner: format!("runner-{id}"),
            pool_id: pool.to_owned(),
            profile_id: if cpu_millis == 1000 { "platform" } else { id }.to_owned(),
            target_id: "target".to_owned(),
            for_a_run: false,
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

    /// A request, whether it has a job, and the machines that could take it.
    type Case = (QueuedRequest, bool, &'static [&'static str]);

    /// Which of `cases`, in the order of admission, have no place, when each of `left`
    /// has that much CPU and `places` runners of pool `a` went.
    fn unserved(left: &[(&str, i64)], places: usize, cases: &[Case]) -> Vec<String> {
        // As if one runner had held all of it.
        let one_by_one: Vec<_> = left.iter().map(|(on, cpu)| (*on, vec![*cpu])).collect();
        unserved_with(left, &one_by_one, places, cases)
    }

    /// The same, when each runner that went leaves as much as `one_by_one` says.
    fn unserved_with(
        left: &[(&str, i64)],
        one_by_one: &[(&str, Vec<i64>)],
        places: usize,
        cases: &[Case],
    ) -> Vec<String> {
        let coming = Coming {
            machines: left
                .iter()
                .map(|(machine, cpu)| ((*machine).to_owned(), vec![[*cpu, 100, 0]]))
                .collect(),
            one_by_one: one_by_one
                .iter()
                .map(|(machine, each)| {
                    let each = each.iter().map(|cpu| vec![[*cpu, 100, 0]]).collect();
                    ((*machine).to_owned(), each)
                })
                .collect(),
            places: HashMap::from([("a".to_owned(), places)]),
        };
        let order: Vec<_> = cases
            .iter()
            .zip(0..)
            .map(|((request, ..), created_at)| InLine {
                id: request.id.clone(),
                pool_id: request.pool_id.clone(),
                created_at,
                rank: 0,
            })
            .collect();
        let with_a_job = cases
            .iter()
            .filter(|(_, for_a_job, _)| *for_a_job)
            .map(|(request, ..)| request.runner.clone())
            .collect();
        let machines: Vec<_> = ["m1", "m2"]
            .map(|machine| {
                let on_it = cases.iter().filter(|(_, _, on)| on.contains(&machine));
                let queued = on_it.map(|(request, ..)| request.clone()).collect();
                (machine.to_owned(), waiting(queued, &with_a_job))
            })
            .into();
        let mut unserved: Vec<_> = coming
            .without_a_place(&order, &machines)
            .into_iter()
            .collect();
        unserved.sort_unstable();
        unserved
    }

    /// A place that comes back first goes to the first request of pool `b`. Its second is
    /// then older than that of `c`, and gets the next.
    #[test]
    fn places_that_come_back_one_at_a_time_go_to_the_oldest_first_of_a_pool() {
        let in_line = |id: &str, pool: &str, created_at, rank| InLine {
            id: id.to_owned(),
            pool_id: pool.to_owned(),
            created_at,
            rank,
        };
        let order = [
            in_line("first-pools", "d", 9, 0),
            in_line("b1", "b", 0, 1),
            in_line("c1", "c", 2, 1),
            in_line("b2", "b", 1, 1),
        ];
        let ids: Vec<_> = one_at_a_time(&order).into_iter().map(|it| it.id).collect();
        assert_eq!(ids, ["first-pools", "b1", "b2", "c1"]);
    }

    /// The room of two runners holds the large request, but comes back in two parts, and
    /// the small one may take the first. So it goes on costing runners, as on its own.
    /// Once one place holds it with what is free beside it, it costs no more.
    #[test]
    fn a_request_that_needs_the_room_of_several_is_never_served_by_parts() {
        let large = (request("1", "a", 2000, false), true, &["m1"][..]);
        let small = (request("2", "b", 1000, false), true, &["m1"][..]);
        let both = [("m1", 2000)];
        for cases in [vec![large.clone()], vec![large.clone(), small]] {
            let parts = unserved_with(&both, &[("m1", vec![1000, 1000])], 2, &cases);
            assert!(parts.contains(&"1".to_owned()), "{parts:?}");
            let one = unserved_with(&both, &[("m1", vec![1000, 2000])], 2, &cases);
            assert!(!one.contains(&"1".to_owned()), "{one:?}");
        }
    }

    /// Three places, 1000, 500 and 500. The first job takes the one that holds the second,
    /// which the two small ones hold only together.
    #[test]
    fn a_place_that_goes_to_an_older_job_serves_no_other() {
        let job = |id| (request(id, "a", 1000, false), true, &["m1"][..]);
        let cases = [job("1"), job("2")];
        let unserved = |each| unserved_with(&[("m1", 2000)], &[("m1", each)], 3, &cases);
        assert_eq!(unserved(vec![1000, 500, 500]), ["2"]);
        assert_eq!(unserved(vec![1000, 1000]), Vec::<String>::new());
        assert_eq!(unserved(vec![2000]), Vec::<String>::new());
    }

    /// One that waits for a prepare elsewhere costs no runner, but may take the place.
    #[test]
    fn a_request_that_waits_for_a_prepare_is_ahead_but_costs_no_runner() {
        let mut preparing = request("1", "a", 1000, false);
        preparing.reason = Some("machines_busy_preparing".to_owned());
        let cases = [
            (preparing, true, &["m1"][..]),
            (request("2", "b", 1000, false), true, &["m1"][..]),
        ];
        assert_eq!(unserved(&[("m1", 1000)], 1, &cases), ["2"]);
    }

    #[test]
    fn a_job_has_a_place_only_behind_all_that_admission_tries_before_it() {
        const M1: &[&str] = &["m1"];
        const BOTH: &[&str] = &["m1", "m2"];
        let a = |id| request(id, "a", 1000, false);
        let full = |id| request(id, "a", 1000, true);
        let b = |id| request(id, "b", 1000, false);
        let large = |id| request(id, "b", 2000, false);
        let one: &[(&str, i64)] = &[("m1", 1000)];
        let none: Vec<&str> = vec![];
        for (what, left, places, cases, expected) in [
            (
                "the only job",
                one,
                1,
                vec![(b("1"), true, M1)],
                none.clone(),
            ),
            (
                "the room was taken",
                &[("m1", 0)],
                1,
                vec![(b("1"), true, M1)],
                vec!["1"],
            ),
            (
                "no runner went there",
                &[("m2", 1000)],
                1,
                vec![(b("1"), true, M1)],
                vec!["1"],
            ),
            (
                "a request without a job is first",
                one,
                1,
                vec![(a("1"), false, M1), (b("2"), true, M1)],
                vec!["2"],
            ),
            (
                "a request without a job is later",
                one,
                1,
                vec![(b("1"), true, M1), (a("2"), false, M1)],
                none.clone(),
            ),
            (
                "an older job on the only machine with room",
                one,
                1,
                vec![(b("1"), true, M1), (a("2"), true, BOTH)],
                vec!["2"],
            ),
            (
                "a place on each",
                &[("m1", 1000), ("m2", 1000)],
                2,
                vec![(a("1"), true, BOTH), (b("2"), true, BOTH)],
                none.clone(),
            ),
            (
                "the first may take the only place of the second",
                &[("m1", 1000), ("m2", 1000)],
                2,
                vec![(a("1"), true, BOTH), (b("2"), true, M1)],
                vec!["2"],
            ),
            (
                "the job counts for the newer request of its pool",
                one,
                1,
                vec![(b("1"), false, M1), (b("2"), true, M1)],
                none.clone(),
            ),
            (
                "one that can use both takes all of the first",
                &[("m1", 2000), ("m2", 2000)],
                2,
                vec![
                    (large("1"), true, &["m2"]),
                    (large("2"), false, BOTH),
                    (a("3"), false, M1),
                    (b("4"), true, M1),
                ],
                vec!["4"],
            ),
            (
                "it needs more",
                one,
                1,
                vec![(large("1"), true, M1)],
                vec!["1"],
            ),
            (
                "the first needs more, the second not",
                one,
                1,
                vec![(large("1"), true, M1), (a("2"), true, M1)],
                vec!["1"],
            ),
            (
                "a full pool, and one of it went",
                one,
                1,
                vec![(full("1"), true, M1)],
                none.clone(),
            ),
            (
                "a full pool, and none of it went",
                one,
                0,
                vec![(full("1"), true, M1)],
                vec!["1"],
            ),
            (
                "a full pool that gets no place takes no room",
                one,
                0,
                vec![(full("1"), true, M1), (b("2"), true, M1)],
                vec!["1"],
            ),
            (
                "one place for two of a full pool",
                &[("m1", 3000)],
                1,
                vec![
                    (full("1"), true, M1),
                    (full("2"), true, M1),
                    (b("3"), true, M1),
                ],
                vec!["2"],
            ),
        ] {
            assert_eq!(unserved(left, places, &cases), expected, "{what}");
        }
    }
}
