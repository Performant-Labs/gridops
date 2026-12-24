//! Removals GitHub did not confirm (#452).
//!
//! A runner that may have a job is removed only once GitHub removed its
//! registration, which it refuses while a job runs, or no longer has it. Any other
//! answer keeps the runner: whatever wanted it gone asks again in the next pass,
//! about the runners that did not fail last time first.
//!
//! An operator who paused the pool or switched the built-in host off does not wait
//! longer than [`ORDER_LIMIT`]. This is kept in memory, so a restart begins that
//! time again, as does a pool that ran in between.

use std::{
    collections::HashMap,
    future::Future,
    sync::{Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use gridops_core::provisioning::may_have_a_job;
use tokio::time::Instant;

use super::{
    Pool, RUNNERS_WITH_AN_OPEN_JOB, Reconciler, Result, Runner, builtin_host, json, runner_event,
};

/// How long GitHub's errors hold up an operator's order.
const ORDER_LIMIT: Duration = Duration::from_mins(10);

/// How long GitHub may take over one removal.
pub(super) const ONE_REMOVAL: Duration = Duration::from_secs(if cfg!(test) { 2 } else { 10 });

/// How long a pass waits for removals in all, however many runners it ends.
const ALL_REMOVALS: Duration = Duration::from_secs(if cfg!(test) { 4 } else { 20 });

/// Orders this close together are one, as are those of successive passes.
const CONTINUOUS: Duration = Duration::from_mins(2);

/// A runner nobody tried to remove for this long is forgotten.
const LIFETIME: Duration = Duration::from_hours(2);

#[derive(Debug)]
struct Attempts {
    last: Instant,
    /// Since when, without a break, an operator has wanted it gone.
    ordered: Option<Instant>,
}

/// By runner id. Shared by every pass of this process.
#[derive(Debug, Default)]
pub(super) struct Removals {
    in_vain: Mutex<HashMap<String, Attempts>>,
    /// What this pass has waited for GitHub.
    waited: Mutex<Duration>,
}

impl Removals {
    fn in_vain(&self) -> MutexGuard<'_, HashMap<String, Attempts>> {
        self.in_vain.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn waited(&self) -> MutexGuard<'_, Duration> {
        self.waited.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn pass_begins(&self) {
        *self.waited() = Duration::ZERO;
    }

    /// When GitHub last failed to confirm the runner's removal. Sorted by it, the
    /// runners it did not fail about come first.
    pub(super) fn failed_at(&self, runner_id: &str) -> Option<Instant> {
        self.in_vain().get(runner_id).map(|attempts| attempts.last)
    }

    /// What GitHub answers to `question`, within [`ONE_REMOVAL`] and what is left of
    /// the pass's [`ALL_REMOVALS`].
    pub(super) async fn ask<T>(&self, question: impl Future<Output = Result<T>>) -> Result<T> {
        let left = ALL_REMOVALS.saturating_sub(*self.waited()).min(ONE_REMOVAL);
        if left.is_zero() {
            anyhow::bail!("GitHub used up this pass's time for removals");
        }
        let began = Instant::now();
        let answer = tokio::time::timeout(left, question).await;
        *self.waited() += began.elapsed();
        answer.unwrap_or_else(|_| Err(anyhow::anyhow!("GitHub gave no answer in time")))
    }

    /// Notes a removal GitHub did not confirm; how long an operator has waited for it.
    fn failed(&self, runner_id: &str, ordered: bool, previous_pass: Option<Instant>) -> Duration {
        let now = Instant::now();
        let mut in_vain = self.in_vain();
        in_vain.retain(|_, attempts| now.duration_since(attempts.last) < LIFETIME);
        let since = in_vain
            .get(runner_id)
            .filter(|attempts| {
                now.duration_since(attempts.last) < CONTINUOUS
                    || previous_pass.is_some_and(|began| attempts.last >= began)
            })
            .and_then(|attempts| attempts.ordered)
            .unwrap_or(now);
        in_vain.insert(
            runner_id.to_owned(),
            Attempts {
                last: now,
                ordered: ordered.then_some(since),
            },
        );
        now.duration_since(since)
    }

    pub(super) fn forget(&self, runner_id: &str) {
        self.in_vain().remove(runner_id);
    }
}

/// Whether `runner` stays, now that GitHub answered the removal of its registration
/// with `error`: unless it can't have a job, or an operator has waited long enough
/// and no open job names it.
pub(super) async fn stays(
    app: &Reconciler,
    pool: &Pool,
    runner: &Runner,
    error: &anyhow::Error,
) -> Result<bool> {
    if runner.status == "failed" || !may_have_a_job(&app.database, &runner.id).await? {
        return Ok(false);
    }
    let ordered = pool.paused
        || builtin_host::retire_when_off(
            gridops_core::builtin_host::is_enabled(&app.database).await,
            runner,
        );
    let waited = app
        .sightings
        .removals
        .failed(&runner.id, ordered, app.sightings.previous_pass());
    if ordered && waited >= ORDER_LIMIT {
        let with_job: Vec<String> = sqlx::query_scalar(RUNNERS_WITH_AN_OPEN_JOB)
            .bind(serde_json::to_string(&[&runner.id])?)
            .bind(i64::MAX)
            .fetch_all(&app.database)
            .await?;
        if with_job.is_empty() {
            tracing::warn!(pool = %pool.id, runner_id = %runner.id, runner = %runner.name, error = ?error, "removing an idle runner without GitHub's answer: the pool is paused, or the built-in host off, and GitHub has failed for minutes");
            runner_event(
                &app.database,
                Some(&pool.id),
                Some(&runner.id),
                "warning",
                "runner.removed_unconfirmed",
                &format!(
                    "Runner {} was removed though GitHub has not confirmed for {} minutes that it has no job: its pool is paused, or the built-in runner host is off. Last error: {error:#}",
                    runner.name,
                    ORDER_LIMIT.as_secs() / 60
                ),
                json!({}),
            )
            .await?;
            return Ok(false);
        }
    }
    tracing::warn!(pool = %pool.id, runner_id = %runner.id, runner = %runner.name, error = ?error, "GitHub did not confirm that a runner has no job; keeping it");
    Ok(true)
}
