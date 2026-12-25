//! What GitHub last showed of the fleet runners a pass asked it about, and since
//! when (#405).
//!
//! `GridOps` knows when a runner's process started, not when the runner began to
//! listen for jobs: that can take minutes, and only GitHub can tell. A pass that
//! wants an idle runner's place asks GitHub about that runner and notes the
//! answer here, and the grace period counts from the first of an unbroken row of
//! equal answers.
//!
//! Kept in memory only. A reconciler that restarts has seen nothing yet, so every
//! grace period starts again, which keeps runners rather than removing them: a
//! runner first seen offline is also only taken once it has been seen offline
//! for the grace period, however long it has run.

use std::{
    collections::HashMap,
    sync::{Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use gridops_core::idle_runner::LastShown;
use tokio::time::Instant;

/// A runner not asked about for this long is forgotten, which is how those that
/// left by another way than [`Sightings::forget`] go. Longer than two passes can
/// be apart: `reconcileIntervalSeconds` is an hour at most.
const LIFETIME: Duration = Duration::from_hours(2);

/// How long a runner shown listening counts as one that can take a job. A pass
/// asks about a runner once a minute at most, and about eight per pool.
const LISTENING_COUNTS_FOR: Duration = Duration::from_mins(5);

/// How GitHub shows a runner.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Shown {
    /// Online and not busy: it listens for jobs.
    Listening,
    Busy,
    Offline,
}

#[derive(Debug)]
struct Sighting {
    shown: Shown,
    since: Instant,
    last: Instant,
    /// GitHub has shown it online or busy at some time.
    connected: bool,
}

/// How long GitHub has shown a runner the way it does now.
#[derive(Clone, Copy, Debug)]
pub(super) struct Noted {
    /// Milliseconds, counted from the first of an unbroken row of equal
    /// answers (or from the first answer).
    pub(super) for_millis: i64,
    /// It was shown online or busy at some time, here or before the answers
    /// stopped being equal.
    pub(super) connected: bool,
}

/// By runner id. Shared by every pass of this process.
#[derive(Debug, Default)]
pub(super) struct Sightings {
    seen: Mutex<HashMap<String, Sighting>>,
    /// When GitHub was last asked about a runner, answered or not.
    asked: Mutex<HashMap<String, Instant>>,
    /// When the pass before this one began, and this one.
    passes: Mutex<(Option<Instant>, Option<Instant>)>,
    /// Since when it has failed to answer about a runner (#434).
    pub(super) unanswered: super::unanswered::Clocks,
    /// Which removals it has not confirmed (#452).
    pub(super) removals: super::removals::Removals,
    /// Which runners were given up for a waiting job (#437).
    pub(super) given_up: super::given_up::GivenUpRunners,
}

impl Sightings {
    fn seen(&self) -> MutexGuard<'_, HashMap<String, Sighting>> {
        self.seen.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Notes that GitHub shows the runner as `shown` now, and says for how long
    /// it has, and whether it was ever shown connected. A first answer counts
    /// from now: how long a runner has run says nothing about how long GitHub
    /// has shown it this way, which is all that this process knows.
    pub(super) fn note(&self, runner_id: &str, shown: Shown) -> Noted {
        let now = Instant::now();
        let mut seen = self.seen();
        seen.retain(|_, sighting| now.duration_since(sighting.last) < LIFETIME);
        let sighting = seen.entry(runner_id.to_owned()).or_insert(Sighting {
            shown,
            since: now,
            last: now,
            connected: false,
        });
        if sighting.shown != shown {
            sighting.shown = shown;
            sighting.since = now;
        }
        sighting.last = now;
        sighting.connected |= shown != Shown::Offline;
        let elapsed = now.duration_since(sighting.since).as_millis();
        Noted {
            for_millis: i64::try_from(elapsed).unwrap_or(i64::MAX),
            connected: sighting.connected,
        }
    }

    /// What GitHub last showed of every runner it was asked about: it decides
    /// which one can be the one that stays for a queued job (#409). A runner
    /// counts as listening only if it was shown so in the last few minutes
    /// ([`LISTENING_COUNTS_FOR`]), or since the pass before this one began: passes
    /// can be further apart.
    pub(super) fn last_shown(&self) -> LastShown {
        let now = Instant::now();
        let previous_pass = self.passes().0;
        let mut last = LastShown::default();
        for (runner, sighting) in self.seen().iter() {
            let recent = now.duration_since(sighting.last) < LISTENING_COUNTS_FOR
                || previous_pass.is_some_and(|began| sighting.last >= began);
            match sighting.shown {
                Shown::Listening if recent => last.listening.insert(runner.clone()),
                Shown::Offline => last.offline.insert(runner.clone()),
                Shown::Listening | Shown::Busy => false,
            };
        }
        last
    }

    fn passes(&self) -> MutexGuard<'_, (Option<Instant>, Option<Instant>)> {
        self.passes.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// When the pass before this one began, and this one.
    pub(super) fn both_passes(&self) -> (Option<Instant>, Option<Instant>) {
        *self.passes()
    }

    /// When the pass before this one began.
    pub(super) fn previous_pass(&self) -> Option<Instant> {
        self.passes().0
    }

    /// A pass over the pools begins.
    pub(super) fn pass_begins(&self) {
        let mut passes = self.passes();
        *passes = (passes.1, Some(Instant::now()));
        self.removals.pass_begins();
    }

    /// Whether GitHub last showed the runner listening for jobs.
    pub(super) fn listens(&self, runner_id: &str) -> bool {
        self.seen()
            .get(runner_id)
            .is_some_and(|sighting| sighting.shown == Shown::Listening)
    }

    fn attempts(&self) -> MutexGuard<'_, HashMap<String, Instant>> {
        self.asked.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// GitHub is being asked about the runner now, and will be asked again no
    /// sooner than the caller's gap says ([`Sightings::asked_within`]), whether
    /// or not it answers.
    pub(super) fn asking(&self, runner_id: &str) {
        let now = Instant::now();
        let mut asked = self.attempts();
        asked.retain(|_, at| now.duration_since(*at) < LIFETIME);
        asked.insert(runner_id.to_owned(), now);
    }

    /// Whether GitHub was asked about the runner within the last `within`.
    pub(super) fn asked_within(&self, runner_id: &str, within: Duration) -> bool {
        self.attempts()
            .get(runner_id)
            .is_some_and(|at| Instant::now().duration_since(*at) < within)
    }

    /// When GitHub was last asked about the runner; never sorts first.
    pub(super) fn last_asked(&self, runner_id: &str) -> Option<Instant> {
        self.attempts().get(runner_id).copied()
    }

    /// The runner is chosen for its removal. What GitHub has not confirmed about it
    /// stays known until it is gone: an operator's order goes on (#452).
    pub(super) fn forget(&self, runner_id: &str) {
        self.unanswered.forget(runner_id);
        self.seen().remove(runner_id);
        self.attempts().remove(runner_id);
    }
}
