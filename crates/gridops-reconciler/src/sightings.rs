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
//! grace period starts again, which keeps runners rather than removing them.

use std::{
    collections::HashMap,
    sync::{Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use tokio::time::Instant;

/// A runner not asked about for this long is forgotten, which is how those that
/// left by another way than [`Sightings::forget`] go. Longer than two passes can
/// be apart: `reconcileIntervalSeconds` is an hour at most.
const LIFETIME: Duration = Duration::from_hours(2);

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
}

/// By runner id. Shared by every pass of this process.
#[derive(Debug, Default)]
pub(super) struct Sightings {
    seen: Mutex<HashMap<String, Sighting>>,
    /// When GitHub was last asked about a runner, answered or not.
    asked: Mutex<HashMap<String, Instant>>,
}

impl Sightings {
    fn seen(&self) -> MutexGuard<'_, HashMap<String, Sighting>> {
        self.seen.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Notes that GitHub shows the runner as `shown` now, and answers for how
    /// many milliseconds it has. `None` for a runner that is offline and was
    /// never seen otherwise: it has not connected yet, and how long that has
    /// taken counts from its start, not from here.
    pub(super) fn note(&self, runner_id: &str, shown: Shown) -> Option<i64> {
        let now = Instant::now();
        let mut seen = self.seen();
        seen.retain(|_, sighting| now.duration_since(sighting.last) < LIFETIME);
        if shown == Shown::Offline && !seen.contains_key(runner_id) {
            return None;
        }
        let sighting = seen.entry(runner_id.to_owned()).or_insert(Sighting {
            shown,
            since: now,
            last: now,
        });
        if sighting.shown != shown {
            sighting.shown = shown;
            sighting.since = now;
        }
        sighting.last = now;
        let elapsed = now.duration_since(sighting.since).as_millis();
        Some(i64::try_from(elapsed).unwrap_or(i64::MAX))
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

    /// The runner is being removed.
    pub(super) fn forget(&self, runner_id: &str) {
        self.seen().remove(runner_id);
        self.attempts().remove(runner_id);
    }
}
