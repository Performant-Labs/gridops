//! A request that needs the room of several runners is placed within a bound on full
//! machines (#477).
//!
//! Room comes back one runner at a time, and a smaller request takes each place as it
//! comes. So a platform whose requests found no room for an hour has one machine held for
//! it: the one that lacks the least. No other platform's runner is placed there until the
//! platform has its place, so the machine's free room only grows. Nothing that runs is
//! touched, and one machine at most is held at a time, for the platform that waits longest
//! of those a machine can be held for.
//!
//! How long a platform waits is kept in `fleet_room_waits`, since a request is given up
//! after ten minutes and made anew. Every time in that table is the slice's own `now`.

use std::{cmp::Ordering, collections::HashSet};

use sqlx::{Row as _, Sqlite, SqlitePool, Transaction, sqlite::SqliteRow};

use super::{
    ALLOCATIONS, AdmissionOutcome, Candidate, Pass, QUEUED_SCAN, admit, allocated, asks, budget,
    domain_path, probe, requested, runner_is_gone,
};
use crate::fleet::{
    authorization::Principal,
    domain::ResourceAmount,
    service::{FleetError, WorkloadKind},
    store,
};

/// How long a platform waits for room before a machine is held for it: one hour, as long as
/// it goes without a place before its turn comes ahead of a pool that is first on shared
/// machines (`turn_after_millis!`, #461).
const HOLD_AFTER_MILLIS: i64 = 3_600_000;

/// How long the machine stays held when no request of the platform waits. One is given up
/// after [`QUEUE_TIMEOUT_MILLIS`](crate::fleet::targets::QUEUE_TIMEOUT_MILLIS), and its pool
/// asks again in one of its next passes, with many slices in between.
const HOLD_GRACE_MILLIS: i64 = 5 * 60_000;

/// A platform nobody asked a runner of for this long waits no more. Longer than a request
/// lives, so a platform that still waits never goes unseen for it.
const QUIET_MILLIS: i64 = 30 * 60_000;

/// How often it is noted that a platform still waits.
const SEEN_EVERY_MILLIS: i64 = 60_000;

/// The reason of a request that the held machine has room for.
pub(super) const HELD: &str = "machine_held_for_a_larger_request";

/// The platforms that wait for room, the longest first, and whether a runner of theirs is
/// asked for now. Binds nothing.
const ROOM_WAITS: &str = concat!(
    "SELECT w.profile_id,w.pool_id,w.waiting_since,w.seen_at,w.held_host_id,
            EXISTS (SELECT 1 FROM workload_intents i
                     WHERE i.status='queued' AND i.pool_id=w.pool_id AND i.profile_id=w.profile_id
                       AND i.kind='ci_runner'
                       AND NOT EXISTS (SELECT 1 FROM workload_placements p WHERE p.intent_id=i.id)
                       AND NOT ",
    runner_is_gone!(),
    ") AS asked_for
       FROM fleet_room_waits w
      ORDER BY w.waiting_since,w.profile_id,w.pool_id"
);

/// What persistent runners hold of a resource domain: it doesn't come back. Binds the
/// domain and its machine.
const PERSISTENT_ALLOCATIONS: &str = "SELECT a.cpu_millis,a.memory_mib,a.disk_bytes
       FROM capacity_allocations a JOIN workload_placements p ON p.id=a.placement_id
      WHERE a.domain_id=? AND a.host_id=? AND a.state != 'released'
        AND json_extract(p.config_snapshot_json,'$.mode')='persistent'";

#[derive(Debug, Clone, PartialEq, Eq)]
struct Platform {
    profile: String,
    pool: String,
}

impl Platform {
    fn asks(&self, intent: &store::IntentRow) -> bool {
        self.profile == intent.profile_id && self.pool == intent.pool_id
    }
}

/// A row of `fleet_room_waits`.
#[derive(Debug, Clone)]
struct Wait {
    platform: Platform,
    since: i64,
    seen_at: i64,
    held: Option<String>,
    /// A runner of the platform is asked for now.
    asked_for: bool,
}

#[derive(Debug)]
struct Hold {
    platform: Platform,
    machine: String,
}

/// How far a machine is from taking a request: the largest part of the request it lacks.
#[derive(Debug, Clone, Copy)]
struct Shortfall {
    lacks: u128,
    of: u128,
}

impl Shortfall {
    const NONE: Self = Self { lacks: 0, of: 1 };

    /// Exact: each factor is below 2^64 or 2^63.
    fn compare(self, other: Self) -> Ordering {
        (self.lacks * other.of).cmp(&(other.lacks * self.of))
    }
}

/// The machine closest to taking one of a platform's requests, of those looked at so far.
#[derive(Debug, Default)]
struct Search {
    closest: Option<(Shortfall, String)>,
}

/// What came of a platform's turn.
enum Turn {
    Placed,
    /// No machine took a request; the one to hold, if any can be.
    Refused(Option<String>),
    /// No request was there to try.
    NothingAsked,
}

/// The platforms that wait for room, as one slice sees them, and the machine it keeps shut.
#[derive(Debug)]
pub(super) struct RoomWaits {
    now: i64,
    waits: Vec<Wait>,
    /// Rows of platforms that went quiet are still in the table.
    quiet: bool,
    hold: Option<Hold>,
    /// The platform a machine was held for has its place: who is next isn't decided yet.
    undecided: bool,
    /// Set while a platform's turn looks for a machine to hold.
    search: Option<Search>,
}

impl RoomWaits {
    /// Nobody waits and nothing is held.
    pub(super) const fn none(now: i64) -> Self {
        Self {
            now,
            waits: Vec::new(),
            quiet: false,
            hold: None,
            undecided: false,
            search: None,
        }
    }

    pub(super) async fn load(pool: &SqlitePool, now: i64) -> Result<Self, FleetError> {
        let (waits, quiet): (Vec<Wait>, Vec<Wait>) = sqlx::query(ROOM_WAITS)
            .fetch_all(pool)
            .await?
            .iter()
            .map(|row| Wait {
                platform: Platform {
                    profile: row.get("profile_id"),
                    pool: row.get("pool_id"),
                },
                since: row.get("waiting_since"),
                seen_at: row.get("seen_at"),
                held: row.get("held_host_id"),
                asked_for: row.get("asked_for"),
            })
            .partition(|wait| wait.seen_at >= now - QUIET_MILLIS);
        Ok(Self {
            waits,
            quiet: !quiet.is_empty(),
            ..Self::none(now)
        })
    }

    pub(super) const fn undecided(&self) -> bool {
        self.undecided
    }

    /// Gives each platform that waited its hour its turn, the longest wait first, and holds
    /// a machine for the first that finds no place and has one to hold. Answers how many
    /// got a place.
    pub(super) async fn serve_due(
        &mut self,
        pool: &SqlitePool,
        controller: &Principal,
    ) -> Result<usize, FleetError> {
        self.undecided = false;
        let due: Vec<Wait> = self
            .waits
            .iter()
            .filter(|wait| {
                self.now - wait.since >= HOLD_AFTER_MILLIS
                    && (wait.asked_for || self.now - wait.seen_at <= HOLD_GRACE_MILLIS)
            })
            .cloned()
            .collect();
        let queued = if due.is_empty() {
            Vec::new()
        } else {
            sqlx::query(QUEUED_SCAN)
                .bind(self.now)
                .bind(-1_i64)
                .fetch_all(pool)
                .await?
        };
        let mut admitted = 0;
        for wait in due {
            let machine = match self.turn(pool, controller, &queued, &wait.platform).await? {
                Turn::Placed => {
                    admitted += 1;
                    continue;
                }
                Turn::Refused(machine) => machine,
                Turn::NothingAsked => wait.held,
            };
            if self.hold.is_none() {
                self.hold = machine.map(|machine| Hold {
                    platform: wait.platform,
                    machine,
                });
            }
        }
        self.write_down(pool).await?;
        Ok(admitted)
    }

    /// Tries the platform's requests in the order of the scan, one for each [`Asks`](super::Asks),
    /// until one has a place. Of the machines they could have, the closest to fitting any of
    /// them is the one to hold: which request is the oldest changes each time one is made anew.
    async fn turn(
        &mut self,
        pool: &SqlitePool,
        controller: &Principal,
        queued: &[SqliteRow],
        platform: &Platform,
    ) -> Result<Turn, FleetError> {
        self.search = Some(Search::default());
        let mut without_a_place = HashSet::new();
        for row in queued {
            if row.get::<&str, _>("profile_id") != platform.profile
                || row.get::<&str, _>("pool_id") != platform.pool
                || row.get::<&str, _>("kind") != WorkloadKind::CiRunner.as_str()
            {
                continue;
            }
            let asks = asks(row);
            if without_a_place.contains(&asks) {
                continue;
            }
            let request: &str = row.get("id");
            let outcome = if let Some(settled) = probe(pool, controller, request, self).await? {
                settled
            } else {
                let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
                let outcome = admit(&mut tx, controller, request, self).await?;
                tx.commit().await?;
                outcome
            };
            match outcome {
                AdmissionOutcome::Admitted => {
                    self.search = None;
                    return Ok(Turn::Placed);
                }
                AdmissionOutcome::Queued => {
                    without_a_place.insert(asks);
                }
                AdmissionOutcome::Noop => {}
            }
        }
        let closest = self.search.take().and_then(|search| search.closest);
        Ok(if without_a_place.is_empty() {
            Turn::NothingAsked
        } else {
            Turn::Refused(closest.map(|(_, machine)| machine))
        })
    }

    /// Brings the table up to date, if anything changed. It never waits for the write lock
    /// (#395): `SQLite` refuses a transaction that has read at once when another writer is
    /// at work. The next slice does it then, and this one goes by what it knows.
    async fn write_down(&mut self, pool: &SqlitePool) -> Result<(), FleetError> {
        let mut changed = Vec::new();
        for (index, wait) in self.waits.iter().enumerate() {
            let seen_at = if wait.asked_for && self.now - wait.seen_at >= SEEN_EVERY_MILLIS {
                self.now
            } else {
                wait.seen_at
            };
            let held = self
                .hold
                .as_ref()
                .filter(|hold| hold.platform == wait.platform)
                .map(|hold| hold.machine.clone());
            if seen_at != wait.seen_at || held != wait.held {
                changed.push((
                    index,
                    Wait {
                        seen_at,
                        held,
                        ..wait.clone()
                    },
                ));
            }
        }
        if changed.is_empty() && !self.quiet {
            return Ok(());
        }
        let mut tx = pool.begin().await?;
        match self.write_waits(&mut tx, &changed).await {
            Ok(()) => tx.commit().await?,
            Err(error) => {
                tx.rollback().await?;
                return if crate::db::sqlite_busy(&error) {
                    Ok(())
                } else {
                    Err(error.into())
                };
            }
        }
        self.quiet = false;
        for (index, wait) in changed {
            self.waits[index] = wait;
        }
        Ok(())
    }

    async fn write_waits(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        changed: &[(usize, Wait)],
    ) -> Result<(), sqlx::Error> {
        // The read that keeps the writes from waiting.
        sqlx::query("SELECT 1 FROM fleet_room_waits LIMIT 1")
            .fetch_optional(&mut **tx)
            .await?;
        if self.quiet {
            sqlx::query("DELETE FROM fleet_room_waits WHERE seen_at<?")
                .bind(self.now - QUIET_MILLIS)
                .execute(&mut **tx)
                .await?;
        }
        for (_, wait) in changed {
            // Not a wait that began since this slice read the table.
            sqlx::query(
                "UPDATE fleet_room_waits SET seen_at=?,held_host_id=?
                  WHERE profile_id=? AND pool_id=? AND waiting_since=?",
            )
            .bind(wait.seen_at)
            .bind(&wait.held)
            .bind(&wait.platform.profile)
            .bind(&wait.platform.pool)
            .bind(wait.since)
            .execute(&mut **tx)
            .await?;
        }
        Ok(())
    }

    /// Whether `machine` is kept from `intent`: held for another platform. Only runners of a
    /// pool are kept back, not a fix sandbox.
    pub(super) fn keeps_back(&self, intent: &store::IntentRow, machine: &str) -> bool {
        is_runner(intent)
            && self
                .hold
                .as_ref()
                .is_some_and(|hold| hold.machine == machine && !hold.platform.asks(intent))
    }

    /// A machine that may run the request of the platform whose turn it is, but has no room
    /// for it now or still prepares other runners.
    pub(super) async fn consider(
        &mut self,
        tx: &mut Transaction<'_, Sqlite>,
        candidate: &Candidate,
    ) -> Result<(), FleetError> {
        let Some(search) = &mut self.search else {
            return Ok(());
        };
        let Some(shortfall) = shortfall(tx, candidate).await? else {
            return Ok(());
        };
        // Of equal ones the first, in the order admission tries them.
        if search
            .closest
            .as_ref()
            .is_none_or(|(least, _)| shortfall.compare(*least) == Ordering::Less)
        {
            search.closest = Some((shortfall, candidate.host_id.clone()));
        }
        Ok(())
    }

    /// `intent` was refused for room: the wait of its platform begins, unless it waits
    /// already. False for a probe that would have to write that.
    pub(super) async fn refused_for_room(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        intent: &store::IntentRow,
        pass: Pass,
    ) -> Result<bool, FleetError> {
        if !is_runner(intent) {
            return Ok(true);
        }
        let quiet_before = self.now - QUIET_MILLIS;
        if pass == Pass::Probe {
            return Ok(sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM fleet_room_waits
                                 WHERE profile_id=? AND pool_id=? AND seen_at>=?)",
            )
            .bind(&intent.profile_id)
            .bind(&intent.pool_id)
            .bind(quiet_before)
            .fetch_one(&mut **tx)
            .await?);
        }
        sqlx::query(
            "INSERT INTO fleet_room_waits (profile_id,pool_id,waiting_since,seen_at)
             VALUES (?1,?2,?3,?3)
             ON CONFLICT(profile_id,pool_id) DO UPDATE
                SET waiting_since=excluded.waiting_since,seen_at=excluded.seen_at,held_host_id=NULL
              WHERE fleet_room_waits.seen_at<?4",
        )
        .bind(&intent.profile_id)
        .bind(&intent.pool_id)
        .bind(self.now)
        .bind(quiet_before)
        .execute(&mut **tx)
        .await?;
        Ok(true)
    }

    /// `intent` has its place: the wait of its platform is over, and so is the hold for it.
    pub(super) async fn placed(
        &mut self,
        tx: &mut Transaction<'_, Sqlite>,
        intent: &store::IntentRow,
    ) -> Result<(), FleetError> {
        if !is_runner(intent) {
            return Ok(());
        }
        sqlx::query("DELETE FROM fleet_room_waits WHERE profile_id=? AND pool_id=?")
            .bind(&intent.profile_id)
            .bind(&intent.pool_id)
            .execute(&mut **tx)
            .await?;
        self.waits.retain(|wait| !wait.platform.asks(intent));
        if self
            .hold
            .take_if(|hold| hold.platform.asks(intent))
            .is_some()
        {
            self.undecided = true;
        }
        Ok(())
    }
}

fn is_runner(intent: &store::IntentRow) -> bool {
    intent.kind == WorkloadKind::CiRunner.as_str()
}

/// How far the machine of `candidate` is from taking it, over every domain it draws from;
/// `None` if it can't take it even once all but its persistent runners have ended.
async fn shortfall(
    tx: &mut Transaction<'_, Sqlite>,
    candidate: &Candidate,
) -> Result<Option<Shortfall>, FleetError> {
    let request = axes(requested(candidate)?);
    let mut largest = Shortfall::NONE;
    for domain in domain_path(tx, &candidate.domain_id, &candidate.host_id).await? {
        let budget = axes(budget(&domain)?);
        let host = &candidate.host_id;
        let used = axes(allocated(tx, ALLOCATIONS, &domain, host).await?);
        let stays = axes(allocated(tx, PERSISTENT_ALLOCATIONS, &domain, host).await?);
        for axis in 0..request.len() {
            if request[axis] + stays[axis] > budget[axis] {
                return Ok(None);
            }
            if request[axis] == 0 {
                continue;
            }
            let here = Shortfall {
                lacks: (request[axis] + used[axis]).saturating_sub(budget[axis]),
                of: request[axis],
            };
            if here.compare(largest) == Ordering::Greater {
                largest = here;
            }
        }
    }
    Ok(Some(largest))
}

fn axes(amount: ResourceAmount) -> [u128; 3] {
    [
        amount.cpu_millis().into(),
        amount.memory_mib().into(),
        amount.disk_bytes().into(),
    ]
}
