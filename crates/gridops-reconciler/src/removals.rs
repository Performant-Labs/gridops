//! Removals GitHub did not confirm (#452).
//!
//! A runner that may have a job is removed only once GitHub removed its
//! registration, which it refuses while a job runs, or no longer has it. Any other
//! answer keeps the runner, as does a question there was no time for: whatever
//! wanted it gone asks again in the next pass, about the runners that did not fail
//! last time first.
//!
//! An operator who paused the pool or switched the built-in host off does not wait
//! longer than [`LIMIT`], but GitHub has been asked about the runner by then. After
//! as long the operator is told of any other runner that can't go. This is kept in
//! memory, so a restart begins that time again, as does a pool that ran in between.

use std::{
    collections::HashMap,
    future::Future,
    sync::{Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use gridops_core::provisioning::may_have_a_job;
use tokio::time::Instant;

use super::{Pool, Reconciler, Result, Runner, builtin_host, json, load_pool, runner_event};

/// How long GitHub's failures hold up an operator's order, and how long they last
/// before the operator is told of them.
const LIMIT: Duration = Duration::from_mins(10);

/// How long GitHub may take over one removal.
pub(super) const ONE_REMOVAL: Duration =
    Duration::from_millis(if cfg!(test) { 1_500 } else { 10_000 });

/// The same, once it has given no answer in time about a runner of this pass, or
/// about this one before. It answers within a second when it works.
const ONE_MORE: Duration = Duration::from_millis(if cfg!(test) { 1_000 } else { 3_000 });

/// How long a pass waits for removals in all, however many runners it ends.
const ALL_REMOVALS: Duration = Duration::from_millis(if cfg!(test) { 3_000 } else { 20_000 });

/// Wishes this close together are one, as are those of successive passes.
const CONTINUOUS: Duration = Duration::from_mins(2);

/// A runner nobody wanted gone for this long is forgotten.
const LIFETIME: Duration = Duration::from_hours(2);

#[derive(Debug)]
struct Unconfirmed {
    /// Since when it has been wanted gone, without a break of [`LIMIT`], and until
    /// when.
    since: Instant,
    wanted: Instant,
    /// Since when an operator has, without any break.
    ordered: Option<Instant>,
    /// When GitHub, asked about it, last failed; `None` if it was never asked.
    failed: Option<Instant>,
    /// GitHub gave no answer in time then.
    hung: bool,
    /// The operator has been told.
    told: bool,
}

impl Unconfirmed {
    fn new(now: Instant) -> Self {
        Self {
            since: now,
            wanted: now,
            ordered: None,
            failed: None,
            hung: false,
            told: false,
        }
    }

    fn goes_on(&self, now: Instant, previous_pass: Option<Instant>) -> bool {
        now.duration_since(self.wanted) < CONTINUOUS
            || previous_pass.is_some_and(|began| self.wanted >= began)
    }
}

/// What this pass has waited for GitHub.
#[derive(Debug, Default)]
struct Waited {
    time: Duration,
    hung: bool,
}

/// When the pass before this one began, and this one.
type Passes = (Option<Instant>, Option<Instant>);

/// By runner id. Shared by every pass of this process.
#[derive(Debug, Default)]
pub(super) struct Removals {
    unconfirmed: Mutex<HashMap<String, Unconfirmed>>,
    waited: Mutex<Waited>,
}

impl Removals {
    fn unconfirmed(&self) -> MutexGuard<'_, HashMap<String, Unconfirmed>> {
        self.unconfirmed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn waited(&self) -> MutexGuard<'_, Waited> {
        self.waited.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn pass_begins(&self) {
        *self.waited() = Waited::default();
    }

    /// When GitHub last failed to confirm the runner's removal. Sorted by it, the
    /// runners it did not fail about come first.
    pub(super) fn failed_at(&self, runner_id: &str) -> Option<Instant> {
        self.unconfirmed().get(runner_id)?.failed
    }

    /// How long GitHub may take over this runner now; `None` when it is not to be
    /// asked: it has failed about it in this pass, the pass has no time left, or it
    /// hung on it and others wait for their turn: any it was never asked about, and
    /// those it hung on longer ago.
    fn time_for(&self, runner_id: &str, (previous, this): Passes) -> Option<Duration> {
        let now = Instant::now();
        let unconfirmed = self.unconfirmed();
        let known = unconfirmed.get(runner_id);
        let failed = known.and_then(|runner| runner.failed);
        if failed.is_some_and(|at| this.is_some_and(|began| at >= began)) {
            return None;
        }
        let hung = known.is_some_and(|runner| runner.hung);
        let waits_longer = |other: &Unconfirmed| {
            (other.failed.is_none() || other.hung && other.failed < failed)
                && other.goes_on(now, previous)
        };
        if hung && unconfirmed.values().any(waits_longer) {
            return None;
        }
        let waited = self.waited();
        let time = if hung || waited.hung {
            ONE_MORE
        } else {
            ONE_REMOVAL
        };
        (ALL_REMOVALS.saturating_sub(waited.time) >= time).then_some(time)
    }

    /// What GitHub answers to `question` about the runner; `None` when it was not
    /// asked, which says nothing about the runner nor about GitHub.
    pub(super) async fn ask<T>(
        &self,
        runner_id: &str,
        passes: Passes,
        question: impl Future<Output = Result<T>>,
    ) -> Option<Result<T>> {
        let time = self.time_for(runner_id, passes)?;
        let began = Instant::now();
        let answer = tokio::time::timeout(time, question).await;
        let hung = answer.is_err();
        {
            let mut waited = self.waited();
            waited.time += began.elapsed();
            waited.hung |= hung;
        }
        let answer =
            answer.unwrap_or_else(|_| Err(anyhow::anyhow!("GitHub gave no answer in time")));
        if answer.is_err() {
            let now = Instant::now();
            let mut unconfirmed = self.unconfirmed();
            let runner = unconfirmed
                .entry(runner_id.to_owned())
                .or_insert_with(|| Unconfirmed::new(now));
            runner.failed = Some(now);
            runner.hung = hung;
        }
        Some(answer)
    }

    /// The runner is wanted gone, by an operator's order or not, and stays for want
    /// of GitHub's word. What is due now, if anything.
    fn wanted(&self, runner_id: &str, ordered: bool, previous_pass: Option<Instant>) -> Due {
        let now = Instant::now();
        let mut unconfirmed = self.unconfirmed();
        unconfirmed.retain(|_, runner| now.duration_since(runner.wanted) < LIFETIME);
        let runner = unconfirmed
            .entry(runner_id.to_owned())
            .or_insert_with(|| Unconfirmed::new(now));
        if !runner.goes_on(now, previous_pass) {
            runner.ordered = None;
            // Passes that choose one of several runners come round to each only now
            // and then.
            if now.duration_since(runner.wanted) >= LIMIT {
                runner.since = now;
                runner.told = false;
            }
        }
        runner.wanted = now;
        runner.ordered = ordered.then(|| runner.ordered.unwrap_or(now));
        let past = |since: Instant| now.duration_since(since) >= LIMIT;
        // One GitHub was never asked about has not been failed about.
        if runner.failed.is_none() {
            Due::Nothing
        } else if runner.ordered.is_some_and(past) {
            Due::Removal
        } else if !ordered && past(runner.since) && !runner.told {
            runner.told = true;
            Due::Word
        } else {
            Due::Nothing
        }
    }

    pub(super) fn forget(&self, runner_id: &str) {
        self.unconfirmed().remove(runner_id);
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Due {
    Nothing,
    /// The operator is told that the runner can't go.
    Word,
    /// The operator has waited long enough.
    Removal,
}

/// What becomes of a runner whose removal GitHub did not confirm.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum Fate {
    Stays,
    /// It can't have a job.
    Goes,
    /// An operator has waited long enough: once it is gone, the event with this
    /// text is due ([`tell`]).
    GoesUnconfirmed(String),
}

/// What becomes of `runner`, now that GitHub answered the removal of its
/// registration with `error`, or was not asked.
pub(super) async fn fate(
    app: &Reconciler,
    pool: &Pool,
    runner: &Runner,
    error: Option<&anyhow::Error>,
) -> Result<Fate> {
    if runner.status == "failed" || !may_have_a_job(&app.database, &runner.id).await? {
        return Ok(Fate::Goes);
    }
    let removals = &app.sightings.removals;
    let previous_pass = app.sightings.previous_pass();
    let due = removals.wanted(
        &runner.id,
        is_ordered(app, pool, runner).await,
        previous_pass,
    );
    let last = error.map_or_else(
        || "GitHub was not asked again.".to_owned(),
        |error| format!("Last error: {error:#}"),
    );
    let minutes = LIMIT.as_secs() / 60;
    // The order may have been taken back since this pass read the pool.
    if due == Due::Removal
        && let Some(now) = load_pool(&app.database, &pool.id).await?
        && is_ordered(app, &now, runner).await
        && !has_a_job(app, runner).await?
    {
        tracing::warn!(pool = %pool.id, runner_id = %runner.id, runner = %runner.name, last, "removing an idle runner without GitHub's word: the pool is paused, or the built-in host off, and GitHub has failed for minutes");
        return Ok(Fate::GoesUnconfirmed(format!(
            "Runner {} was removed though GitHub has not confirmed for {minutes} minutes that it has no job: its pool is paused, or the built-in runner host is off. {last}",
            runner.name
        )));
    }
    if due == Due::Word {
        tell(
            app,
            pool,
            runner,
            "runner.removal_unconfirmed",
            &format!(
                "Runner {} is to go, but for {minutes} minutes GitHub has not confirmed that it has no job, so it stays. If GitHub never does, delete the runner by hand. {last}",
                runner.name
            ),
        )
        .await?;
    }
    tracing::warn!(pool = %pool.id, runner_id = %runner.id, runner = %runner.name, last, "GitHub did not confirm that a runner has no job; keeping it");
    // An earlier try may have left word to remove the registration of what stays; so
    // may another process that has ended the runner meanwhile.
    sqlx::query(
        "DELETE FROM github_runner_cleanup
          WHERE id=?1 AND EXISTS (SELECT 1 FROM runners WHERE id=?1 AND deleted_at IS NULL)",
    )
    .bind(&runner.id)
    .execute(&app.database)
    .await?;
    Ok(Fate::Stays)
}

/// An operator wants the runner gone.
async fn is_ordered(app: &Reconciler, pool: &Pool, runner: &Runner) -> bool {
    pool.paused
        || builtin_host::retire_when_off(
            gridops_core::builtin_host::is_enabled(&app.database).await,
            runner,
        )
}

/// Whether `GridOps` knows of a job of the runner: its row, read again since GitHub was
/// asked, says that it is busy, or an open job names it.
async fn has_a_job(app: &Reconciler, runner: &Runner) -> Result<bool> {
    Ok(sqlx::query_scalar(concat!(
        "SELECT EXISTS (SELECT 1 FROM runners r WHERE r.id=? AND (r.busy=1 OR ",
        gridops_core::open_job_names_runner!("", "", "r"),
        "))"
    ))
    .bind(&runner.id)
    .fetch_one(&app.database)
    .await?)
}

/// Tells the operator about a runner.
pub(super) async fn tell(
    app: &Reconciler,
    pool: &Pool,
    runner: &Runner,
    event: &str,
    message: &str,
) -> Result<()> {
    runner_event(
        &app.database,
        Some(&pool.id),
        Some(&runner.id),
        "warning",
        event,
        message,
        json!({}),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sightings::Sightings;

    async fn wait(minutes: u64) {
        tokio::time::advance(Duration::from_mins(minutes)).await;
    }

    /// A pass asks about `runners`, on all of which GitHub hangs; which it asked about.
    async fn pass_hangs<'a>(sightings: &Sightings, runners: &[&'a str]) -> Vec<&'a str> {
        sightings.pass_begins();
        let mut asked = Vec::new();
        for runner in runners {
            let answer = sightings
                .removals
                .ask(
                    runner,
                    sightings.both_passes(),
                    std::future::pending::<Result<()>>(),
                )
                .await;
            sightings
                .removals
                .wanted(runner, true, sightings.previous_pass());
            if answer.is_some() {
                asked.push(*runner);
            }
        }
        asked
    }

    /// GitHub hangs on more runners than a pass has time for. Those that come last in
    /// every pass have their turn too.
    #[tokio::test(start_paused = true)]
    async fn every_runner_github_hangs_on_is_asked_about_in_turn() {
        let sightings = Sightings::default();
        let runners = ["a", "b", "c", "d", "e", "f", "g", "of another pool"];
        let mut asked = std::collections::HashSet::new();
        for _ in 0..5 {
            wait(1).await;
            asked.extend(pass_hangs(&sightings, &runners).await);
        }
        assert_eq!(asked.len(), runners.len(), "{asked:?}");
    }

    /// Choosing a runner for its removal again, for whatever work, does not begin the
    /// time of an operator's order anew.
    #[tokio::test(start_paused = true)]
    async fn a_runner_chosen_again_keeps_the_time_of_its_order() {
        let sightings = Sightings::default();
        let mut due = Due::Nothing;
        for _ in 0..12 {
            wait(1).await;
            pass_hangs(&sightings, &["a"]).await;
            sightings.forget("a");
            due = sightings
                .removals
                .wanted("a", true, sightings.previous_pass());
        }
        assert_eq!(due, Due::Removal);
    }

    /// Passes that choose one of several failing runners come round to each every few
    /// minutes. The operator is told of it all the same, once.
    #[tokio::test(start_paused = true)]
    async fn the_operator_is_told_of_a_runner_chosen_now_and_then() {
        let sightings = Sightings::default();
        let mut told = 0;
        for minute in 0..30 {
            wait(1).await;
            sightings.pass_begins();
            if minute % 4 != 0 {
                continue;
            }
            let failure = async { Err::<(), _>(anyhow::anyhow!("It broke")) };
            let removals = &sightings.removals;
            removals.ask("a", sightings.both_passes(), failure).await;
            if removals.wanted("a", false, sightings.previous_pass()) == Due::Word {
                told += 1;
            }
        }
        assert_eq!(told, 1);
    }
}
