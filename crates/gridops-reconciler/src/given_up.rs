//! One freed place costs one warm runner (#437). When an idle runner of a machine is
//! given up for a start request, that is noted here, and the request costs no other
//! runner while the place is on its way: until the machine has proved the runner
//! gone, and then for the rest of that pass, so that admission can give the room to
//! the request. If something else took it, the request may cost another runner in the
//! next pass.
//!
//! Only the runner given up for the request counts. The places of runners whose jobs
//! have ended come back all the time on a busy machine, and may be too small or be
//! taken by others.
//!
//! Kept in memory only: after a restart a request may cost one runner more.

use std::{
    collections::{HashMap, HashSet},
    sync::{Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use tokio::time::Instant;

use super::{Reconciler, Result};

/// A place that takes longer to come back no longer counts. Usually it takes less
/// than a minute.
const HOLD: Duration = Duration::from_mins(5);

#[derive(Debug)]
struct GivenUp {
    runner: String,
    since: Instant,
    /// When a pass first saw that the place is free.
    free: Option<Instant>,
}

/// The runner given up for each start request, by the request's id. Shared by every
/// pass of this process.
#[derive(Debug, Default)]
pub(super) struct GivenUpFor(Mutex<HashMap<String, GivenUp>>);

impl GivenUpFor {
    fn all(&self) -> MutexGuard<'_, HashMap<String, GivenUp>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Notes that `runner` goes for `request`, unless another does already.
    pub(super) fn note(&self, request: &str, runner: &str) -> bool {
        let mut all = self.all();
        if all
            .get(request)
            .is_some_and(|other| other.runner != runner && other.since.elapsed() < HOLD)
        {
            return false;
        }
        all.insert(
            request.to_owned(),
            GivenUp {
                runner: runner.to_owned(),
                since: Instant::now(),
                free: None,
            },
        );
        true
    }

    /// `runner` stays after all.
    pub(super) fn stays(&self, runner: &str) {
        self.all().retain(|_, given_up| given_up.runner != runner);
    }
}

/// The requests that cost no runner now, since the place of one is on its way.
pub(super) async fn served(app: &Reconciler) -> Result<HashSet<String>> {
    let given_up = &app.sightings.given_up;
    let runners: Vec<String> = {
        let mut all = given_up.all();
        all.retain(|_, given_up| given_up.since.elapsed() < HOLD);
        all.values()
            .map(|given_up| given_up.runner.clone())
            .collect()
    };
    if runners.is_empty() {
        return Ok(HashSet::new());
    }
    let coming: Vec<String> = sqlx::query_scalar(
        "SELECT given_up.value FROM json_each(?) given_up
          WHERE EXISTS (SELECT 1 FROM runners r WHERE r.id=given_up.value AND r.deleted_at IS NULL)
             OR EXISTS (SELECT 1 FROM workload_placements p WHERE p.workload_id=given_up.value
                   AND (p.local_absence_proven_at IS NULL OR p.delayed_starts_excluded_at IS NULL
                        OR EXISTS (SELECT 1 FROM capacity_allocations room
                                    WHERE room.placement_id=p.id AND room.state!='released')))",
    )
    .bind(serde_json::to_string(&runners)?)
    .fetch_all(&app.database)
    .await?;
    let this_pass = app.sightings.both_passes().1;
    let mut all = given_up.all();
    all.retain(|_, given_up| {
        if coming.contains(&given_up.runner) || !runners.contains(&given_up.runner) {
            return true;
        }
        let free = *given_up.free.get_or_insert_with(Instant::now);
        this_pass.is_none_or(|began| began <= free)
    });
    Ok(all.keys().cloned().collect())
}
