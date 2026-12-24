//! Since when GitHub has failed to say whether a fleet runner is idle (#434).
//!
//! A runner GitHub gives no answer about is never removed: it may have a job. But
//! it must not hold up a waiting run for ever either, so its failures are timed.
//! After [`WARN_AFTER`] the operator gets an event; after [`LIMIT`] a second one,
//! and from then on its place is no room for a run
//! ([`github_gives_no_answer!`](gridops_core::github_gives_no_answer)), so another
//! pool can take the run's jobs. The runner and its machine's capacity stay as
//! they are. The first answer about it ends that.
//!
//! The clock counts failures of this one runner, not of GitHub: it stands still
//! while GitHub answers nothing else either, or limits the rate. So an outage,
//! however long, marks no runner. A question about something else of the same
//! installation tells the two apart ([`Doubt`]). Nor does it run while GitHub does
//! not accept `GridOps` itself.
//!
//! The clock is kept in memory. The events are in the database, and a restarted
//! reconciler goes on from the last one: it loses less than [`WARN_AFTER`].

use std::{
    collections::HashMap,
    future::Future,
    sync::{Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use gridops_core::{
    GitHubRefused,
    per_run::{
        GITHUB_ANSWERS_AGAIN_EVENT, GITHUB_GIVES_NO_ANSWER_EVENT, GITHUB_IS_LATE_EVENT,
        UNANSWERED_RUNNERS,
    },
};
use tokio::time::Instant;

use super::{
    Pool, Reconciler, Result, Runner, SqlitePool, app_credentials, installation_token, json,
    now_millis, registration_target, runner_event,
};

/// When the operator is told that GitHub gives no answer about a runner.
pub(super) const WARN_AFTER: Duration = Duration::from_mins(5);

/// When a runner's place stops counting as room for a run: as long as a runner
/// may take to register, after which nothing is expected of it any more.
pub(super) const LIMIT: Duration = Duration::from_mins(10);

/// How long an answer about something else shows that GitHub works.
const WORKS_FOR: Duration = Duration::from_secs(60);

/// Two failures this close together count for the time between them, as do two in
/// successive passes. Of a longer time in which nobody asked, only this much
/// counts.
const CONTINUOUS: Duration = Duration::from_mins(2);

/// A question with less time than this that got no answer in it says nothing about
/// its runner: others had used up the pass's time.
const FAIR_TIME: Duration = Duration::from_secs(5);

/// A runner without a failure for this long is forgotten.
const LIFETIME: Duration = Duration::from_hours(2);

#[derive(Debug)]
struct Clock {
    ran: Duration,
    /// The last failure, if it counted.
    counted: Option<Instant>,
    last: Instant,
}

/// The failures by runner id, and when GitHub last answered anything, by
/// installation. Shared by every pass of this process.
#[derive(Debug, Default)]
pub(super) struct Clocks {
    failing: Mutex<HashMap<String, Clock>>,
    answered: Mutex<HashMap<i64, Instant>>,
}

impl Clocks {
    fn failing(&self) -> MutexGuard<'_, HashMap<String, Clock>> {
        self.failing.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn answered(&self) -> MutexGuard<'_, HashMap<i64, Instant>> {
        self.answered.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// When the last question about the runner failed; none if it was answered.
    /// Never sorts first.
    pub(super) fn failed_at(&self, runner_id: &str) -> Option<Instant> {
        self.failing().get(runner_id).map(|clock| clock.last)
    }

    /// Whether GitHub has answered something about the installation just now.
    pub(super) fn works(&self, installation: i64) -> bool {
        self.answered()
            .get(&installation)
            .is_some_and(|at| at.elapsed() < WORKS_FOR)
    }

    fn note_answer(&self, installation: i64) {
        self.answered().insert(installation, Instant::now());
    }

    /// Notes a failure and says how long the clock has run. `told` is how far the
    /// standing events say it is: a clock not known yet starts there, and one that
    /// is past the first event although none stands was ended by another process.
    /// `previous_pass` is when the pass before this one began.
    fn failed(
        &self,
        runner_id: &str,
        counts: bool,
        told: Duration,
        previous_pass: Option<Instant>,
    ) -> Duration {
        let now = Instant::now();
        let mut failing = self.failing();
        failing.retain(|_, clock| now.duration_since(clock.last) < LIFETIME);
        let clock = failing.entry(runner_id.to_owned()).or_insert(Clock {
            ran: told,
            counted: None,
            last: now,
        });
        if told.is_zero() && clock.ran >= WARN_AFTER {
            clock.ran = Duration::ZERO;
            clock.counted = None;
        }
        clock.ran = clock.ran.max(told);
        if counts && let Some(before) = clock.counted {
            let passed = now.duration_since(before);
            clock.ran += if previous_pass.is_some_and(|began| before >= began) {
                passed
            } else {
                passed.min(CONTINUOUS)
            };
        }
        clock.counted = counts.then_some(now);
        clock.last = now;
        clock.ran
    }

    pub(super) fn forget(&self, runner_id: &str) {
        self.failing().remove(runner_id);
    }
}

/// Which events about the runner still stand: no later one says that GitHub
/// answers again. A warning from before `since` counts no more: nobody has asked
/// about the runner for long.
async fn standing_events(
    database: &SqlitePool,
    runner_id: &str,
    since: i64,
) -> Result<Vec<String>> {
    Ok(sqlx::query_scalar(
        "SELECT DISTINCT told.event FROM runner_events told
          WHERE told.runner_id=?1 AND (told.event=?3 OR (told.event=?2 AND told.created_at>=?5))
            AND NOT EXISTS (SELECT 1 FROM runner_events answered
              WHERE answered.runner_id=told.runner_id AND answered.event=?4
                AND answered.created_at>=told.created_at)",
    )
    .bind(runner_id)
    .bind(GITHUB_IS_LATE_EVENT)
    .bind(GITHUB_GIVES_NO_ANSWER_EVENT)
    .bind(GITHUB_ANSWERS_AGAIN_EVENT)
    .bind(since)
    .fetch_all(database)
    .await?)
}

/// The idle runners of the pool whose places are no room because GitHub gives no
/// answer about them.
pub(super) async fn marked(database: &SqlitePool, pool_id: &str) -> Result<Vec<String>> {
    Ok(sqlx::query_scalar(UNANSWERED_RUNNERS)
        .bind(pool_id)
        .fetch_all(database)
        .await?)
}

/// `GridOps` has no installation token to ask with. That says nothing about the
/// runner that the question was about.
#[derive(Debug)]
pub(super) struct NoToken;

impl std::fmt::Display for NoToken {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("no GitHub installation token")
    }
}

/// How long the questions of a [`Doubt`] may take together.
const DOUBT_LIMIT: Duration = Duration::from_secs(3);

/// What a pass asks GitHub about GitHub itself, per pool, once a question about a
/// runner has failed: each thing once per installation, and all of it within
/// [`DOUBT_LIMIT`]. That time is its own, so that it takes none from the questions
/// about the runners, and is not used up by one of those that hangs.
pub(super) struct Doubt {
    time_left: Duration,
    works: HashMap<i64, bool>,
    suspended: HashMap<i64, bool>,
}

impl Doubt {
    pub(super) fn new() -> Self {
        Self {
            time_left: DOUBT_LIMIT,
            works: HashMap::new(),
            suspended: HashMap::new(),
        }
    }

    /// What `question` answers, if it does within the time left.
    async fn within<T>(&mut self, question: impl Future<Output = Result<T>>) -> Option<T> {
        let asked = Instant::now();
        let answer = tokio::time::timeout(self.time_left, question).await;
        self.time_left = self.time_left.saturating_sub(asked.elapsed());
        answer.ok()?.ok()
    }

    /// Whether GitHub answers something else about where `runner` is registered.
    /// Any answer will do but a server error, a rate limit, or that it does not
    /// accept the token.
    async fn github_works(&mut self, app: &Reconciler, pool: &Pool, runner: &Runner) -> bool {
        if let Some(works) = self.works.get(&runner.installation_id) {
            return *works;
        }
        let path = match registration_target(pool, runner) {
            gridops_core::RunnerTarget::Repository { owner, repository } => {
                format!("/repos/{owner}/{repository}/actions/runners?per_page=1")
            }
            gridops_core::RunnerTarget::Organization { organization } => {
                format!("/orgs/{organization}/actions/runners?per_page=1")
            }
        };
        let works = self
            .within(async {
                let Some(token) = installation_token(app, runner.installation_id).await? else {
                    return Ok(false);
                };
                let answer = app.github.try_get(&path, &token).await?;
                Ok(!answer.status.is_server_error()
                    && !answer.rate_limited
                    && answer.status.as_u16() != 401)
            })
            .await
            .unwrap_or(false);
        self.works.insert(runner.installation_id, works);
        if works {
            app.sightings.unanswered.note_answer(runner.installation_id);
        }
        works
    }

    /// Whether the installation is suspended: as GitHub says now, or else as its
    /// webhook said last.
    async fn suspended(&mut self, app: &Reconciler, installation: i64) -> bool {
        if let Some(suspended) = self.suspended.get(&installation) {
            return *suspended;
        }
        let now = self
            .within(async {
                let (app_id, key) = app_credentials(app)
                    .await?
                    .ok_or_else(|| anyhow::anyhow!("GitHub App credentials are unavailable"))?;
                let now = app
                    .github
                    .installation_with_credentials(installation, &app_id, &key)
                    .await?;
                Ok(now.suspended_at.is_some())
            })
            .await;
        let suspended = match now {
            Some(suspended) => suspended,
            None => sqlx::query_scalar::<_, bool>(
                "SELECT suspended_at IS NOT NULL FROM installations WHERE id=?",
            )
            .bind(installation)
            .fetch_optional(&app.database)
            .await
            .ok()
            .flatten()
            .unwrap_or(false),
        };
        self.suspended.insert(installation, suspended);
        suspended
    }
}

/// GitHub has said how the runner is.
pub(super) async fn answered(app: &Reconciler, pool: &Pool, runner: &Runner) {
    let clocks = &app.sightings.unanswered;
    clocks.note_answer(runner.installation_id);
    clocks.forget(&runner.id);
    let told = async {
        if standing_events(&app.database, &runner.id, 0)
            .await?
            .is_empty()
        {
            return Ok(());
        }
        tracing::info!(pool = %pool.id, runner_id = %runner.id, "GitHub answers again about a fleet runner; its place counts again");
        runner_event(
            &app.database,
            Some(&pool.id),
            Some(&runner.id),
            "info",
            GITHUB_ANSWERS_AGAIN_EVENT,
            &format!(
                "GitHub answers again about runner {}. Its place counts as before.",
                runner.name
            ),
            json!({ "runnerName": runner.name }),
        )
        .await
    };
    if let Err(error) = told.await {
        tracing::warn!(runner_id = %runner.id, error = ?error, "could not record that GitHub answers again about a fleet runner");
    }
}

/// Why there is no answer about a runner.
pub(super) enum Failure<'a> {
    /// GitHub answered with an error, or could not be asked.
    Error(&'a anyhow::Error),
    /// Nothing came within this time.
    NoAnswerIn(Duration),
}

/// GitHub has not said how the runner is. Tells the operator when that has lasted,
/// and marks the runner at the limit. Changes nothing else. `worked` is whether
/// GitHub had answered something else just before ([`Clocks::works`]).
///
/// A refusal of this question (such as `403` with requests to spare) is GitHub's
/// answer, so it needs no other proof that GitHub works. That it does not accept
/// `GridOps` (`401`, or no token) concerns every runner and does not count. A
/// suspended installation, by GitHub's own word about it and not by the refusal's
/// text, is not waited for: it lasts until a person ends it.
pub(super) async fn failed(
    app: &Reconciler,
    pool: &Pool,
    runner: &Runner,
    failure: Failure<'_>,
    worked: bool,
    doubt: &mut Doubt,
) {
    let clocks = &app.sightings.unanswered;
    let (mut refused, mut limited, mut accepted) = (false, false, true);
    let error = match failure {
        // The others had used up the time.
        Failure::NoAnswerIn(time) if time < FAIR_TIME => return,
        Failure::NoAnswerIn(_) => "no answer in time".to_owned(),
        Failure::Error(error) => {
            if let Some(answer) = error.downcast_ref::<GitHubRefused>() {
                limited = answer.rate_limited;
                refused = answer.status.is_client_error() && !limited;
                accepted = answer.status.as_u16() != 401;
            }
            accepted &= !error.is::<NoToken>();
            format!("{error:#}").chars().take(300).collect::<String>()
        }
    };
    let recorded = async {
        let recent = now_millis() - i64::try_from(LIFETIME.as_millis())?;
        let standing = standing_events(&app.database, &runner.id, recent).await?;
        let stands = |event: &str| standing.iter().any(|standing| standing == event);
        let marked = stands(GITHUB_GIVES_NO_ANSWER_EVENT);
        let told = if marked {
            LIMIT
        } else if stands(GITHUB_IS_LATE_EVENT) {
            WARN_AFTER
        } else {
            Duration::ZERO
        };
        let is_suspended = refused && !marked && doubt.suspended(app, runner.installation_id).await;
        let counts = accepted
            && !limited
            && (refused || worked || doubt.github_works(app, pool, runner).await);
        let ran = clocks.failed(&runner.id, counts, told, app.sightings.previous_pass());
        let at_the_limit = is_suspended || ran >= LIMIT;
        let (event, message) = if at_the_limit && !marked {
            let why = if is_suspended {
                format!(
                    "The GitHub App installation of runner {} is suspended.",
                    runner.name
                )
            } else {
                format!(
                    "GitHub has given no answer about runner {} for {} minutes.",
                    runner.name,
                    LIMIT.as_secs() / 60
                )
            };
            tracing::warn!(pool = %pool.id, runner_id = %runner.id, runner = %runner.name, suspended = is_suspended, error = %error, "GitHub gives no answer about a fleet runner: limit reached; its place is no room for a run any more, and the runner stays");
            (
                GITHUB_GIVES_NO_ANSWER_EVENT,
                format!(
                    "{why} Its place no longer counts as room for a workflow run, so another pool can take the run's jobs. The runner stays, because it may have a job. Last error: {error}"
                ),
            )
        } else if ran >= WARN_AFTER && standing.is_empty() {
            tracing::warn!(pool = %pool.id, runner_id = %runner.id, runner = %runner.name, error = %error, "GitHub has given no answer about a fleet runner for minutes");
            (
                GITHUB_IS_LATE_EVENT,
                format!(
                    "GitHub has given no answer about runner {} for {} minutes, while it answers other questions. The runner keeps its place. Last error: {error}",
                    runner.name,
                    WARN_AFTER.as_secs() / 60
                ),
            )
        } else {
            return Ok(());
        };
        runner_event(
            &app.database,
            Some(&pool.id),
            Some(&runner.id),
            "warning",
            event,
            &message,
            json!({ "runnerName": runner.name, "error": error, "suspended": is_suspended }),
        )
        .await
    };
    if let Err(error) = recorded.await {
        tracing::warn!(runner_id = %runner.id, error = ?error, "could not record that GitHub gives no answer about a fleet runner");
    }
}
