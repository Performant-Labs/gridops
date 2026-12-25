//! Runners registered for one workflow run (#409), in a pass: how they share a
//! pool with its plain runners, and when they are removed.
//!
//! A per-run runner is started for a waiting job and is of no use to any other
//! run. So it is never one of a pool's minimum or desired count, never kept
//! warm, and leaves by its own clean-up ([`clean_up`]) instead of the rules that
//! shrink a pool. It shares the pool's maximum with the plain runners.
//! What a run still needs, and the test that makes a removal safe, are in
//! `gridops_core::per_run`.
//!
//! # What a start stands for
//!
//! For one need: the jobs of one run; one plain job that no idle runner can take, but
//! only while a run waits in a pool that also uses the built-in host; or the pool's
//! desired count. Its platform is the one that need has: the run's or the job's own,
//! and for the desired count the one that lacks the most. In a pass it is made or not
//! made. One that is not made ends only the starts with the same need, since they would
//! get the same answer, and a provider or a platform that refused is asked by no other.
//! Everything else goes on. It uses nothing up: the desired count bounds the runners
//! made, not the starts tried, and a start not made holds no place, except the one a
//! run keeps ([`KeptPlaces`]). Nor does it leave anything to others: what the desired
//! count has for one job is not for a runner of another kind, except to refill the
//! pool's minimum. Only an error ends the pass. ([`Starting::end`], [`starts`], #432)

use std::{
    collections::{HashMap, HashSet},
    sync::{Mutex, MutexGuard, PoisonError},
};

use anyhow::{Context as _, Result};
use gridops_core::{
    JobWithoutRunner, PoolDemand, PoolPlaces, RepositoryCapacity, RunTarget, RunnerPurpose,
    fleet::{FleetService, targets},
    idle_runner::{LastShown, jobs_need_runner},
    now_millis,
    per_run::{
        ANOTHER_RUNNER_IS_CLAIMED, CLAIM_SETTLED_RUNNER, QUEUED_RUN_STARTS, SETTLED_RUN_RUNNERS,
        SETTLED_RUNNERS, UNWANTED_RUN_STARTS,
    },
    pool_places, pool_room_for_runs,
};
use serde_json::json;
use sqlx::SqliteConnection;

use super::{
    GivesUp, Lookups, ManagerView, Pool, ProvisionAttempt, Reconciler, RunStart, Runner,
    active_status, builtin_host, cleanup_unrecorded_manager_runner, compatible_runner_provider,
    delete_runner, early_pass::PassKind, fleet, host_may_admit, platform_placement,
    reachable_providers, release_runner_capacity, reserve_runner_capacity, run_start, runners,
    system_event, tart_lane, vm_slots_report,
};

/// How long a runner must have been connected, and its run without a waiting
/// job, before the clean-up removes it: a job event may still be on its way.
const GRACE_MILLIS: i64 = 2 * 60_000;

/// A runner recorded on the built-in host but without a container this long
/// after was lost with the reconciler that started it: a start is made within
/// the pass that records it, or in the Tart lane. As long as a fleet runner
/// has to register.
const LOST_START_MILLIS: i64 = 10 * 60_000;

pub(super) fn is_for_a_run(runner: &Runner) -> bool {
    runner.target_run_id.is_some()
}

/// The runners started for any job, which the pool's desired count, scale-down
/// and rebalancing are about.
pub(super) fn plain(runners: &[Runner]) -> Vec<Runner> {
    runners
        .iter()
        .filter(|runner| !is_for_a_run(runner))
        .cloned()
        .collect()
}

/// How many of `runners` are in service for one run each.
pub(super) fn active_for_runs(runners: &[Runner]) -> i64 {
    let active = runners
        .iter()
        .filter(|runner| is_for_a_run(runner) && active_status(&runner.status))
        .count();
    i64::try_from(active).unwrap_or(i64::MAX)
}

/// How long a run keeps a place that a warm runner left for it, the first time
/// ([`KeptPlaces::limit`]). The built-in host may be full for hours, and the place
/// could serve other jobs.
const KEPT_FOR_MILLIS: i64 = 30 * 60_000;

/// The place each pool keeps for one run, by pool (#432): a warm runner on a
/// machine was given up for a run that the built-in host is to start. The place
/// comes free only passes later, and the host may be busy then. The run keeps it
/// until its runner is up; otherwise the pool's minimum or a job behind the run
/// would fill it with a runner that the run costs again.
///
/// Kept in memory only: after a restart such a run may cost one more.
#[derive(Debug, Default)]
pub(super) struct KeptPlaces(Mutex<HashMap<String, OfPool>>);

#[derive(Debug, Default)]
struct OfPool {
    run: Option<Kept>,
    /// The host took no run in the time a place was kept, or refused one for good:
    /// until it admits one, no runner is given up for it before it has.
    once_admitted: bool,
    /// The run whose time ran out, and how often.
    in_vain: Option<(RunTarget, u32)>,
}

#[derive(Clone, Debug)]
struct Kept {
    run: RunTarget,
    since: i64,
    /// A start for the run was made, and has the place unless it fails.
    started: bool,
}

impl KeptPlaces {
    fn pools(&self) -> MutexGuard<'_, HashMap<String, OfPool>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A run that keeps a place already has no more time: another reconciler, which
    /// knows of no kept place, may have filled it. If a start has that place, this is
    /// one for the run's next job.
    fn keep(&self, pool: &Pool, run: &RunTarget) {
        let mut pools = self.pools();
        let kept = pools.entry(pool.id.clone()).or_default();
        let before = kept
            .run
            .take()
            .filter(|kept| kept.run == *run && !kept.started);
        kept.run = Some(Kept {
            run: run.clone(),
            since: before.map_or_else(now_millis, |kept| kept.since),
            started: false,
        });
        kept.once_admitted = false;
        if kept.in_vain.as_ref().is_some_and(|(of, _)| of != run) {
            kept.in_vain = None;
        }
    }

    fn started(&self, pool: &Pool, started: bool) {
        if let Some(kept) = self
            .pools()
            .get_mut(&pool.id)
            .and_then(|kept| kept.run.as_mut())
        {
            kept.started = started;
        }
    }

    /// The run whose start has the pool's kept place, though its runner is not up yet.
    pub(super) fn in_use(&self, pool: &Pool) -> Option<RunTarget> {
        let pools = self.pools();
        let kept = pools.get(&pool.id)?.run.as_ref()?;
        kept.started.then(|| kept.run.clone())
    }

    /// The place is no run's any more: the run started, or waits here no more.
    fn let_go(&self, pool: &Pool) {
        self.pools().remove(&pool.id);
    }

    /// The host did not take the run. `too_late`: not in the time it had.
    fn let_go_in_vain(&self, pool: &Pool, too_late: bool) {
        if let Some(kept) = self.pools().get_mut(&pool.id) {
            kept.once_admitted = true;
            if let Some(Kept { run, .. }) = kept.run.take()
                && too_late
            {
                let before = kept.in_vain.take().map_or(0, |(_, times)| times);
                kept.in_vain = Some((run, before + 1));
            }
        }
    }

    /// How long the pool's run keeps its place: twice as long after each time that
    /// was not enough, so that the line for the Mac can't outlast every try.
    fn limit(&self, pool: &Pool) -> i64 {
        let times = self
            .pools()
            .get(&pool.id)
            .and_then(|kept| kept.in_vain.as_ref().map(|(_, times)| *times))
            .unwrap_or_default();
        KEPT_FOR_MILLIS << times.min(6)
    }

    /// The host admitted a run of the pool.
    pub(super) fn host_admits(&self, pool: &Pool) {
        if let Some(kept) = self.pools().get_mut(&pool.id) {
            kept.once_admitted = false;
        }
    }

    fn once_admitted(&self, pool: &Pool) -> bool {
        self.pools()
            .get(&pool.id)
            .is_some_and(|kept| kept.once_admitted)
    }

    /// The run that keeps a place in the pool.
    #[cfg(test)]
    pub(super) fn run(&self, pool: &str) -> Option<i64> {
        let pools = self.pools();
        Some(pools.get(pool)?.run.as_ref()?.run.run_id)
    }

    /// Makes every kept place older, as time does.
    #[cfg(test)]
    pub(super) fn age(&self, minutes: i64) {
        for kept in self.pools().values_mut() {
            if let Some(kept) = &mut kept.run {
                kept.since -= minutes * 60_000;
            }
        }
    }
}

/// The run `pool` keeps a place for now: none while its runner starts, which has
/// the place, and it is the run's again when that start fails. The place is let go
/// once the runner is up, when the run waits here no more, when nothing of the
/// built-in host that is in reach runs its jobs, and after [`KeptPlaces::limit`].
pub(super) async fn kept_place(
    app: &Reconciler,
    view: &ManagerView,
    pool: &Pool,
    builtin_enabled: bool,
    demand: &PoolDemand,
) -> Result<Option<RunTarget>> {
    let kept = app
        .kept_places
        .pools()
        .get(&pool.id)
        .and_then(|kept| kept.run.clone());
    let Some(Kept {
        run,
        since,
        started,
    }) = kept
    else {
        return Ok(None);
    };
    let waits = demand.wanted.contains(&RunnerPurpose::Run(run.clone()));
    if started {
        match newest_runner(app, pool, &run).await? {
            Some((_, true)) => {
                app.kept_places.let_go(pool);
                return Ok(None);
            }
            Some((status, _)) if status == "starting" => return Ok(None),
            Some((status, _)) if active_status(&status) => {
                app.kept_places.let_go(pool);
                return Ok(None);
            }
            _ => {
                app.kept_places.started(pool, false);
                // The start may have failed since the demand was read, with the run's
                // job covered by it. The next pass knows whether it still waits.
                if !waits {
                    return Ok(Some(run));
                }
            }
        }
    }
    if pool.paused || !waits {
        app.kept_places.let_go(pool);
        return Ok(None);
    }
    let labels = serde_json::from_str::<Vec<String>>(&pool.labels).unwrap_or_default();
    let (providers, _) = reachable_providers(view, pool, builtin_enabled);
    let in_reach =
        compatible_runner_provider(&providers, &run.labels, &labels, pool.exclusive_labels)
            .is_some();
    let too_late = now_millis().saturating_sub(since) >= app.kept_places.limit(pool);
    if !in_reach || too_late {
        app.kept_places.let_go_in_vain(pool, too_late);
        return Ok(None);
    }
    Ok(Some(run))
}

/// The status of the run's newest runner in the pool that no machine was asked for, which
/// is that of its last start on the built-in host, and whether it has registered. Only
/// such a start has a kept place; the run may have another runner on a machine (#453).
async fn newest_runner(
    app: &Reconciler,
    pool: &Pool,
    run: &RunTarget,
) -> Result<Option<(String, bool)>> {
    Ok(sqlx::query_as(
        "SELECT status,registered_at IS NOT NULL FROM runners
          WHERE pool_id=? AND target_run_id=? AND lower(target_run_label)=lower(?)
            AND NOT EXISTS (SELECT 1 FROM workload_intents asked WHERE asked.workload_id=runners.id)
          ORDER BY created_at DESC,id LIMIT 1",
    )
    .bind(&pool.id)
    .bind(run.run_id)
    .bind(&run.label)
    .fetch_optional(&app.database)
    .await?)
}

/// The pool's places as the start being made, for `run` or a plain one, sees them:
/// without those that are not for it ([`Starting::withheld`]). A kept place is the run's
/// until its runner is up. A start on the Mac runs beside the pass and may fail at any
/// moment of it, so whether it still has the place is asked after the places are read.
async fn places_for(
    app: &Reconciler,
    pool: &Pool,
    run: Option<&RunTarget>,
    starting: &mut Starting<'_>,
) -> Result<PoolPlaces> {
    let places = pool_places(&app.database, &pool.id).await?;
    let its_own = run.is_some_and(|run| starting.keeps_place_for(run));
    let mut withheld = 0;
    if starting.behind_the_kept_place() && !its_own {
        withheld += 1 + requests_before(app, pool, run, starting).await?;
    }
    if let Some(started) = &starting.in_use
        && run != Some(started)
    {
        let newest = newest_runner(app, pool, started).await?;
        withheld += i64::from(!newest.is_some_and(|(status, _)| active_status(&status)));
    }
    starting.withheld = withheld;
    Ok(places.without(withheld))
}

/// Notes that a start for `purpose` was made: a plain runner more, or the place kept for
/// that run is in use.
pub(super) fn made(
    app: &Reconciler,
    pool: &Pool,
    purpose: &RunnerPurpose,
    starting: &mut Starting<'_>,
) {
    match purpose {
        RunnerPurpose::Plain => {
            starting.plain_made += 1;
            starting.jobs_made += usize::from(starting.job().is_some());
        }
        RunnerPurpose::Run(run) if starting.keeps_place_for(run) => {
            app.kept_places.started(pool, true);
            starting.in_use = starting.kept_place.take();
        }
        RunnerPurpose::Run(_) => {}
    }
}

/// The built-in host refused a start for `purpose`. The run keeps its place while
/// the host is only full; any other refusal says nothing about when it could start.
pub(super) fn host_refused(
    app: &Reconciler,
    pool: &Pool,
    purpose: &RunnerPurpose,
    waits_for_room: bool,
    starting: &mut Starting<'_>,
) {
    if let RunnerPurpose::Run(run) = purpose
        && !waits_for_room
        && starting.keeps_place_for(run)
    {
        starting.kept_place = None;
        app.kept_places.let_go_in_vain(pool, false);
    }
}

/// Keeps the place that a warm runner on a machine has just left for `run`, whose
/// turn it is ([`KeptPlaces`]). The pool keeps one place: one that another run keeps
/// stays that run's.
async fn keep_for(
    app: &Reconciler,
    pool: &Pool,
    run: &RunTarget,
    starting: &mut Starting<'_>,
) -> Result<()> {
    if starting.kept_place.is_some() && !starting.keeps_place_for(run) {
        return Ok(());
    }
    starting.kept_place = Some(run.clone());
    starting.kept_turn = Some(starting.at);
    app.kept_places.keep(pool, run);
    free_the_kept_place(app, pool, starting).await
}

/// Keeps the place that a runner has just left, for no start in particular, for the run
/// that is first in line, if only the built-in host runs its jobs: a machine's request
/// would hold its own place in line. Otherwise the pool's minimum fills it, with a runner
/// that the run costs again (#453).
pub(super) async fn keep_for_the_first_run(
    app: &Reconciler,
    view: &ManagerView,
    pool: &Pool,
    builtin_enabled: bool,
    starting: &mut Starting<'_>,
) -> Result<()> {
    let Some(RunnerPurpose::Run(run)) = starting.demand.wanted.first() else {
        return Ok(());
    };
    if starting.kept_place.is_some() || starting.in_use.is_some() {
        return Ok(());
    }
    let labels = serde_json::from_str::<Vec<String>>(&pool.labels).unwrap_or_default();
    let (providers, _) = reachable_providers(view, pool, builtin_enabled);
    let profiles = fleet::profiles(app, &pool.id).await?;
    if compatible_runner_provider(&providers, &run.labels, &labels, pool.exclusive_labels).is_none()
        || fleet::run_profile(app, pool, builtin_enabled, &profiles, run)
            .await?
            .is_some()
    {
        return Ok(());
    }
    starting.at = 0;
    keep_for(app, pool, run, starting).await
}

/// Withdraws the start requests behind the run that keeps a place, plain or for a
/// later run, that would take it: a machine takes them as soon as it has room, and
/// they hold no place until then. As many stay as the pool has other places, the
/// first of them.
pub(super) async fn free_the_kept_place(
    app: &Reconciler,
    pool: &Pool,
    starting: &Starting<'_>,
) -> Result<()> {
    let Some(turn) = starting
        .kept_place
        .as_ref()
        .and_then(|run| starting.turn(run))
    else {
        return Ok(());
    };
    let waiting = waiting_requests(app, pool).await?;
    if waiting.is_empty() {
        return Ok(());
    }
    let places = pool_places(&app.database, &pool.id).await?;
    let others = usize::try_from(places.for_a_run + places.coming_back - 1).unwrap_or_default();
    let too_many = waiting.len().saturating_sub(others);
    let mut behind: Vec<(usize, String)> = waiting
        .into_iter()
        .filter_map(|(request, runner, _)| Some((after(starting.demand, &runner)?, request)))
        .filter(|(after, _)| *after > turn)
        .collect();
    // Stable, so requests for one turn stay the last first.
    behind.sort_by_key(|(after, _)| std::cmp::Reverse(*after));
    let behind: Vec<String> = behind
        .into_iter()
        .take(too_many)
        .map(|(_, request)| request)
        .collect();
    give_way(app, &behind).await
}

/// The pool's start requests that wait for a machine, the last first, each with its
/// runner and whether that is for a run.
async fn waiting_requests(app: &Reconciler, pool: &Pool) -> Result<Vec<(String, String, bool)>> {
    Ok(sqlx::query_as(
        "SELECT request.id,request.workload_id,asking.target_run_id IS NOT NULL
           FROM workload_intents request JOIN runners asking ON asking.id=request.workload_id
          WHERE request.status='queued' AND request.pool_id=?
            AND asking.status='starting' AND asking.deleted_at IS NULL
          ORDER BY request.created_at DESC,request.id DESC",
    )
    .bind(&pool.id)
    .fetch_all(&app.database)
    .await?)
}

/// How many requests that wait for a machine go before the start being made, for
/// `run` or a plain one, which comes after a run that keeps a place. Each is to have
/// one of the pool's other places; a start that took it would only be withdrawn
/// again ([`free_the_kept_place`]). A plain start counts those for runs: the plain
/// ones are in [`PoolPlaces::left_behind_runs`].
async fn requests_before(
    app: &Reconciler,
    pool: &Pool,
    run: Option<&RunTarget>,
    starting: &Starting<'_>,
) -> Result<i64> {
    let turn = run
        .and_then(|run| starting.turn(run))
        .unwrap_or(starting.at);
    let before = waiting_requests(app, pool)
        .await?
        .iter()
        .filter(|(_, runner, for_a_run)| {
            (run.is_some() || *for_a_run)
                && after(starting.demand, runner).is_none_or(|after| after <= turn)
        })
        .count();
    Ok(i64::try_from(before).unwrap_or(i64::MAX - 1))
}

/// What a pass knows while it starts a pool's runners.
pub(super) struct Starting<'a> {
    pub(super) demand: &'a PoolDemand,
    /// In an early round (#426) no runner is given up and GitHub isn't asked.
    pub(super) kind: PassKind,
    /// The pool also starts runners on the built-in host. In one that runs on machines
    /// only nothing changes for the turn of a plain job (#432).
    pub(super) mixed: bool,
    /// The turn of the start being made, as [`starts`] gives it.
    pub(super) at: usize,
    /// The platforms a run waits for a machine of, each with the first turn after
    /// that run's. No start from that turn on asks for one there.
    waited_for: HashMap<String, usize>,
    /// The built-in host's providers that refused, deferred or held back a
    /// start: the pass asks them for no other, and goes on with the rest.
    pub(super) refused: HashSet<String>,
    /// The needs the pass starts nothing more for ([`Starting::end`]): runs and the
    /// desired count here, and the plain jobs by what they ask for.
    done: Vec<RunnerPurpose>,
    done_jobs: Vec<&'a JobWithoutRunner>,
    /// How many plain runners the pool's desired count lacked when the pass began, and
    /// how many its minimum did.
    plain_missing: usize,
    below_minimum: usize,
    /// How many plain runners the pass has started, and how many of them for a job of
    /// their own.
    plain_made: usize,
    jobs_made: usize,
    /// The run that keeps a place waits for it, so `kept` has that one too.
    kept_has_its_own: bool,
    /// How many runners the desired count holds for each job that waits: the pool's
    /// `queue_scale_factor`.
    pub(super) for_each_job: usize,
    /// How many warm runners it has given up for a run.
    pub(super) made_places: i64,
    /// The start being made has no place yet: a warm runner gives way for it once
    /// the built-in host has admitted it ([`make_way`]), or a machine can take it
    /// ([`make_way_on_machines`]). Every route of `provision` has to ask for that.
    pub(super) makes_way: bool,
    /// Set once a run that could start waits for a place: how many are on their
    /// way back.
    coming_back: Option<i64>,
    /// How many of those are kept for the runs that wait for them.
    kept: i64,
    /// The run that keeps a place while the built-in host is busy ([`KeptPlaces`]).
    pub(super) kept_place: Option<RunTarget>,
    /// Its turn. None while its job doesn't wait as far as this pass knows: then the
    /// place is withheld from every start.
    pub(super) kept_turn: Option<usize>,
    /// The run whose start has the kept place ([`KeptPlaces::in_use`]).
    pub(super) in_use: Option<RunTarget>,
    /// How many of the pool's places are not for the start being made ([`places_for`]):
    /// the kept one, if that run had its turn, those for the requests between the two,
    /// and the one of a start that failed.
    pub(super) withheld: i64,
    /// The pool asked the Mac in this pass only to keep its turn.
    asked_for_a_turn: bool,
    /// Why the Mac then had no slot for it.
    pub(super) host_waits: Option<String>,
    /// What it may still ask GitHub about the pool's machine runners (#405).
    pub(super) lookups: Lookups,
}

impl<'a> Starting<'a> {
    pub(super) fn new(
        demand: &'a PoolDemand,
        kind: PassKind,
        mixed: bool,
        plain_missing: usize,
        below_minimum: usize,
    ) -> Self {
        Self {
            demand,
            kind,
            mixed,
            at: 0,
            waited_for: HashMap::new(),
            refused: HashSet::new(),
            done: Vec::new(),
            done_jobs: Vec::new(),
            plain_missing,
            below_minimum,
            plain_made: 0,
            jobs_made: 0,
            for_each_job: 1,
            kept_has_its_own: false,
            made_places: 0,
            makes_way: false,
            coming_back: None,
            kept: 0,
            kept_place: None,
            kept_turn: None,
            in_use: None,
            withheld: 0,
            asked_for_a_turn: false,
            host_waits: None,
            lookups: Lookups::new(),
        }
    }

    /// Where the next start for `run` stands among the jobs the pool still starts
    /// runners for.
    fn turn(&self, run: &RunTarget) -> Option<usize> {
        self.demand
            .wanted
            .iter()
            .enumerate()
            .skip(self.at)
            .find(|(_, purpose)| matches!(purpose, RunnerPurpose::Run(wanted) if wanted == run))
            .map(|(turn, _)| turn)
    }

    fn keeps_place_for(&self, run: &RunTarget) -> bool {
        self.kept_place.as_ref() == Some(run)
    }

    /// Whether the start being made comes after the run that keeps a place, which
    /// has had its turn in this pass then.
    fn behind_the_kept_place(&self) -> bool {
        self.kept_place.is_some() && self.kept_turn.is_none_or(|turn| turn < self.at)
    }

    /// The job that the plain start being made is for, while a run waits in a mixed
    /// pool. A warm runner may go for it, so the new one has to be of use to that very
    /// job: any other would leave the job waiting, and the next one go (#432). None for
    /// a runner of the desired count.
    fn job(&self) -> Option<&'a JobWithoutRunner> {
        jobs(self.demand, self.mixed)
            .iter()
            .find(|job| job.at == self.at)
    }

    /// Whether a start for the need of this one, which is for `purpose`, was not made in
    /// this pass.
    pub(super) fn ended(&self, purpose: &RunnerPurpose) -> bool {
        match (purpose, self.job()) {
            (RunnerPurpose::Plain, Some(job)) => self
                .done_jobs
                .iter()
                .any(|done| (done.repository_id, &done.labels) == (job.repository_id, &job.labels)),
            _ => self.done.contains(purpose),
        }
    }

    /// The start being made, for `purpose`, can't be: neither can another for the same
    /// need in this pass. All others go on.
    pub(super) fn end(&mut self, purpose: &RunnerPurpose) {
        match (purpose, self.job()) {
            (RunnerPurpose::Plain, Some(job)) => self.done_jobs.push(job),
            _ => self.done.push(purpose.clone()),
        }
    }

    /// Whether the pass has started as many plain runners as the pool's desired count
    /// allows for the start being made. A job may use all it lacks. A job's share is that
    /// job's: if it got no runner, one of another kind would not serve it, so a runner
    /// for the count itself takes the share only to refill the pool's minimum.
    pub(super) fn has_all_its_plain_runners(&self) -> bool {
        let bound = if self.job().is_some() {
            self.plain_missing
        } else {
            let without = jobs(self.demand, self.mixed).len() - self.jobs_made;
            let left = self
                .plain_missing
                .saturating_sub(without * self.for_each_job);
            left.max(self.below_minimum)
        };
        self.plain_made >= bound
    }

    /// Whether `places` has one for a plain start. While some are withheld from it only
    /// one that is free now counts: a machine takes a request as soon as the pool has
    /// any place, so one on its way back would be paid with the kept one.
    fn is_free_for_a_plain_start(&self, places: &PoolPlaces) -> bool {
        places.plain > 0 && (self.withheld == 0 || places.for_a_run > places.plain_requests)
    }

    /// The repository and the labels that the start being made is for: those of its
    /// `run`, or of the one job a plain start is for. None for a plain runner that the
    /// pool chooses by what it lacks most.
    pub(super) fn asked_for<'r>(&self, run: Option<&'r RunTarget>) -> Option<(i64, &'r [String])>
    where
        'a: 'r,
    {
        match run {
            Some(run) => Some((run.repository_id, &run.labels)),
            None => self.job().map(|job| (job.repository_id, &*job.labels)),
        }
    }

    /// Whether a run with an earlier turn than `turn` waits for `platform`.
    fn waited_for_before(&self, platform: &str, turn: usize) -> bool {
        self.waited_for
            .get(platform)
            .is_some_and(|first| *first <= turn)
    }

    /// Lets no start from turn `first` on ask for `platform`.
    fn hold(&mut self, platform: &str, first: usize) {
        let held = self.waited_for.entry(platform.to_owned()).or_insert(first);
        *held = first.min(*held);
    }

    /// Notes that `run` waits for `platform`, and withdraws the requests
    /// [`requests_behind`] found there: a machine would take them before a pass
    /// gets to ask for the run.
    async fn waits_for(
        &mut self,
        app: &Reconciler,
        platform: &str,
        run: &RunTarget,
        behind: &[String],
    ) -> Result<()> {
        if let Some(turn) = self.turn(run) {
            self.hold(platform, turn + 1);
        }
        give_way(app, behind).await
    }
}

/// What the pool's next runners are for, in order: the jobs that wait, as the
/// pool serves them, then the plain runners its desired count asks for
/// besides, of which it lacks `plain_missing`. Each with its turn.
///
/// While a run waits in a `mixed` pool ([`Starting::mixed`]) every plain job without a
/// runner has a start of its own, and its turn is its place in [`PoolDemand::wanted`].
/// The starts for the desired count come after all of these, among them the further
/// runners of a job. The list bounds nothing: how many are made is decided as they are
/// ([`Starting::has_all_its_plain_runners`]).
///
/// In every other pool the plain starts are all for the desired count, in the order of
/// the jobs, and the turn is the place among the starts.
pub(super) fn starts(
    demand: &PoolDemand,
    plain_missing: usize,
    mixed: bool,
) -> Vec<(usize, RunnerPurpose)> {
    let jobs = jobs(demand, mixed);
    if !mixed || !a_run_is_wanted(demand) {
        let mut plain_left = plain_missing;
        let mut starts = Vec::new();
        for purpose in &demand.wanted {
            if *purpose == RunnerPurpose::Plain {
                if plain_left == 0 {
                    continue;
                }
                plain_left -= 1;
            }
            starts.push(purpose.clone());
        }
        starts.extend(std::iter::repeat_n(RunnerPurpose::Plain, plain_left));
        return starts.into_iter().enumerate().collect();
    }
    let own = demand.wanted.iter().enumerate().filter(|(at, purpose)| {
        **purpose != RunnerPurpose::Plain || jobs.iter().any(|job| job.at == *at)
    });
    let mut starts: Vec<_> = own.map(|(at, purpose)| (at, purpose.clone())).collect();
    let last = (demand.wanted.len(), RunnerPurpose::Plain);
    starts.extend(std::iter::repeat_n(last, plain_missing));
    starts
}

/// The plain jobs that have a start of their own: those without a runner, while a run
/// waits in a `mixed` pool.
fn jobs(demand: &PoolDemand, mixed: bool) -> &[JobWithoutRunner] {
    if mixed && a_run_is_wanted(demand) {
        &demand.without_a_runner
    } else {
        &[]
    }
}

/// Whether the pool still has a runner to start for a run.
fn a_run_is_wanted(demand: &PoolDemand) -> bool {
    demand
        .wanted
        .iter()
        .any(|purpose| matches!(purpose, RunnerPurpose::Run(_)))
}

/// Why no runner was recorded: the pool is being deleted (#402), or another pass
/// or process was first: its run needs none after all, or the pool is full.
pub(super) async fn not_recorded(app: &Reconciler, pool_id: &str) -> Result<ProvisionAttempt> {
    let pool_stays: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM runner_pools WHERE id=? AND state!='deleting')",
    )
    .bind(pool_id)
    .fetch_one(&app.database)
    .await?;
    Ok(if pool_stays {
        ProvisionAttempt::NoDemand
    } else {
        ProvisionAttempt::PoolDeleting
    })
}

/// The repository of a run or a job, in which its runner is registered in a pool of
/// repositories.
pub(super) async fn repository(app: &Reconciler, id: i64) -> Result<RepositoryCapacity> {
    let (repository_id, installation_id, owner, name) =
        sqlx::query_as("SELECT id,installation_id,owner,name FROM repositories WHERE id=?")
            .bind(id)
            .fetch_optional(&app.database)
            .await?
            .context("the repository of the waiting job is missing")?;
    Ok(RepositoryCapacity {
        repository_id,
        installation_id,
        owner,
        name,
        queued: 0,
        active: 0,
        busy: 0,
        prioritised: 0,
        prioritised_since: None,
    })
}

/// Removes the pool's per-run runners nothing needs any more, and answers how
/// many. A runner that is connecting or has a job is never one of them
/// (`runner_is_settled_idle!`), and one GitHub says has a job is kept by
/// [`delete_runner`].
///
/// - A start request that still waits for a machine is withdrawn once its run
///   has no waiting job, and at once when it can't be served: the pool is
///   paused or has no room left for a run, or no machine of its platform takes
///   work. Its run is then free to be served elsewhere, and the request can't be
///   placed later.
/// - An idle runner goes once its run has had no waiting job for
///   [`GRACE_MILLIS`]. With the pool's setting off there is no clean-up, but
///   no runner may hold a place for ever either, so it goes after the pool's
///   idle timeout, whatever the pool's other runners do. One on a silent
///   machine stays until the machine is back, and one of an earlier epoch of its
///   machine goes whatever its run waits for ([`SETTLED_RUN_RUNNERS`]).
/// - A paused pool, and the built-in host once it is off, keep no idle runner,
///   whatever its run waits for.
/// - A runner whose start was lost in a restart is ended, or its run would
///   count it as on the way for ever.
pub(super) async fn clean_up(
    app: &Reconciler,
    view: &ManagerView,
    pool: &Pool,
    builtin_enabled: bool,
) -> Result<usize> {
    let current = runners(app, &pool.id).await?;
    if !current.iter().any(is_for_a_run) {
        return Ok(0);
    }
    let now = now_millis();
    let idle_for = if pool.per_run_runners {
        GRACE_MILLIS
    } else {
        GRACE_MILLIS.max(pool.idle_timeout_minutes.saturating_mul(60_000))
    };
    let service = FleetService::new(app.database.clone());
    let unwanted: Vec<String> = sqlx::query_scalar(UNWANTED_RUN_STARTS)
        .bind(&pool.id)
        .bind(now - idle_for)
        .fetch_all(&app.database)
        .await?;
    for request in unwanted {
        service
            .withdraw_queued(
                &request,
                "run_needs_no_runner",
                "The workflow run this runner was for has no job waiting.",
            )
            .await?;
    }

    let requests: Vec<(String, String)> = sqlx::query_as(QUEUED_RUN_STARTS)
        .bind(&pool.id)
        .fetch_all(&app.database)
        .await?;
    let full = !requests.is_empty() && pool_room_for_runs(&app.database, &pool.id).await? <= 0;
    let mut takes_work = HashMap::<String, bool>::new();
    for (request, platform) in requests {
        let takes_it = if pool.paused || full {
            false
        } else if let Some(known) = takes_work.get(&platform) {
            *known
        } else {
            let eligible = targets::platform_eligible(&app.database, &platform).await?;
            takes_work.insert(platform.clone(), eligible);
            eligible
        };
        if !takes_it {
            let (code, reason) = if full && !pool.paused {
                (
                    "no_room_for_run",
                    "This pool has no room left for a workflow run's runner.",
                )
            } else {
                (
                    "no_machine_for_run",
                    "No machine of this pool can take the runner now.",
                )
            };
            service.withdraw_queued(&request, code, reason).await?;
        } else if !request_may_be_served(app, pool, &request, &platform).await? {
            let reason = "No machine of this pool may serve the workflow run's repository.";
            service
                .withdraw_queued(&request, "target_not_granted", reason)
                .await?;
        }
    }

    let mut removed = 0;
    let mut settled: Vec<(String, bool)> = sqlx::query_as(SETTLED_RUN_RUNNERS)
        .bind(&pool.id)
        .bind(now - GRACE_MILLIS)
        .bind(now - idle_for)
        .fetch_all(&app.database)
        .await?;
    settled.sort_by_key(|(id, _)| app.sightings.removals.failed_at(id));
    for (id, wanted) in settled {
        let Some(runner) = current.iter().find(|runner| runner.id == id) else {
            continue;
        };
        let drains = pool.paused || builtin_host::retire_when_off(builtin_enabled, runner);
        if (!wanted || drains) && delete_runner(app, view, pool, runner).await? {
            removed += 1;
        }
    }

    for runner in current.iter().filter(|runner| {
        is_for_a_run(runner)
            && runner.status == "starting"
            && !runner.fleet
            && runner.container_id.is_none()
            && runner.updated_at < now - LOST_START_MILLIS
    }) {
        if delete_runner(app, view, pool, runner).await? {
            removed += 1;
            // The manager may have started it just before the restart.
            if let Err(error) = cleanup_unrecorded_manager_runner(app, &runner.id, &runner.provider)
                .await
                .removed
            {
                tracing::warn!(runner_id = %runner.id, error = ?error, "could not look for the container of a lost runner start");
            }
            system_event(
                app,
                Some(&pool.id),
                "warning",
                "Runner start lost",
                "GridOps stopped while it started this runner. Its run gets another if it still needs one.",
                json!({ "runnerId": runner.id, "runId": runner.target_run_id }),
            )
            .await?;
        }
    }
    Ok(removed)
}

/// Whether a machine of `platform` may run a runner for repository `repository`, now
/// or once it is back ([`targets::repository_granted`]). In a pool of
/// repositories a run that none may serve asks for nothing and holds back nobody: its
/// turn comes when an administrator grants a machine its repository (#437). A run that
/// one may serve keeps its turn for as long as that takes. An
/// organization's runs all have one target, which the platform's own check covers.
pub(super) async fn may_be_served(
    app: &Reconciler,
    pool: &Pool,
    platform: &str,
    repository: i64,
) -> Result<bool> {
    Ok(pool.scope != "repository"
        || targets::repository_granted(&app.database, platform, repository).await?)
}

/// [`may_be_served`] for the run that start request `request` is for. Not if the
/// request is for an earlier installation of the app: admission refuses it for good.
async fn request_may_be_served(
    app: &Reconciler,
    pool: &Pool,
    request: &str,
    platform: &str,
) -> Result<bool> {
    let target: Option<(i64, bool)> = sqlx::query_as(
        "SELECT target.repository_id,
                target.retired_at IS NULL AND EXISTS (SELECT 1 FROM repositories repository
                  WHERE repository.id=target.repository_id
                    AND repository.installation_id=target.installation_id)
           FROM workload_intents request
           JOIN fleet_ci_targets target ON target.id=request.target_id
          WHERE request.id=? AND target.repository_id IS NOT NULL",
    )
    .bind(request)
    .fetch_optional(&app.database)
    .await?;
    match target {
        Some((repository, current)) => {
            Ok(current && may_be_served(app, pool, platform, repository).await?)
        }
        None => Ok(true),
    }
}

/// Whether `run` may ask for a machine of `platform`: one takes work now, and one,
/// maybe another, may serve the run ([`may_be_served`]).
pub(super) async fn may_ask_for_a_machine(
    app: &Reconciler,
    pool: &Pool,
    platform: &str,
    run: &RunTarget,
) -> Result<bool> {
    Ok(targets::platform_eligible(&app.database, platform).await?
        && may_be_served(app, pool, platform, run.repository_id).await?)
}

/// How many of those the pool serves before the job that the start request of
/// `runner` is for. `None` for a request made since the demand was read.
fn after(demand: &PoolDemand, runner: &str) -> Option<usize> {
    demand
        .queued_starts
        .iter()
        .find(|start| start.runner == runner)
        .map(|start| start.after)
}

/// The start requests to withdraw so that `run`'s is the next one a machine of
/// `platform` takes: those whose turn comes after the run's, and those of
/// runners already gone. `None` when the run has to wait: no machine of the
/// platform takes work, or a request with an earlier turn waits for one. So a
/// pool has one request waiting per platform, for the run served next, and a
/// later turn never displaces an earlier one. `None` also when no machine may serve
/// the run ([`may_ask_for_a_machine`]), which then holds back nothing.
///
/// A run that waits behind an earlier request holds the platform against every
/// later turn: the requests behind it go at once, and the pass makes no other
/// ([`Starting::waits_for`]), or two places that come free before the next pass
/// would go to the earlier request and to one behind the run. That holds for the
/// rest of the pass, also when a machine takes the earlier request meanwhile.
/// Where no machine takes work the platform is held already
/// ([`hold_platforms_without_machines`]).
///
/// A pool that is first on shared machines has a request for each job instead
/// ([`may_ask_beside`]), made in the order of the runs.
pub(super) async fn requests_behind(
    app: &Reconciler,
    pool: &Pool,
    platform: &str,
    run: &RunTarget,
    starting: &mut Starting<'_>,
) -> Result<Option<Vec<String>>> {
    if !may_ask_for_a_machine(app, pool, platform, run).await? {
        return Ok(None);
    }
    let (demand, turn) = (starting.demand, starting.turn(run));
    let waiting: Vec<(String, String, bool)> = sqlx::query_as(
        "SELECT request.id,request.workload_id,
                COALESCE(runner.status='starting' AND runner.deleted_at IS NULL,0)
           FROM workload_intents request LEFT JOIN runners runner ON runner.id=request.workload_id
          WHERE request.status='queued' AND request.pool_id=? AND request.profile_id=?
            AND request.kind='ci_runner'",
    )
    .bind(&pool.id)
    .bind(platform)
    .fetch_all(&app.database)
    .await?;
    let held = turn.is_some_and(|turn| starting.waited_for_before(platform, turn));
    let mut ahead = false;
    let mut behind = Vec::with_capacity(waiting.len());
    for (request, runner, wanted) in waiting {
        let comes_later =
            matches!((after(demand, &runner), turn), (Some(after), Some(turn)) if after > turn);
        if wanted && !comes_later {
            ahead = true;
        } else {
            behind.push(request);
        }
    }
    let waits = held || (ahead && !may_ask_beside(app, pool, platform, turn, starting).await?);
    if waits {
        starting.waits_for(app, platform, run, &behind).await?;
        return Ok(None);
    }
    Ok(Some(behind))
}

/// Whether a start request for `platform` may be made while others with an earlier turn wait
/// there: in a pool that is first on shared machines (#461), as long as it has fewer open
/// than free places. With one at a time, the places that came free before the next pass went
/// to other pools (#472). Not while a plain job of the pool has an earlier turn: that one
/// waits behind no more than one of the run's requests. A pool that also uses the built-in host keeps to
/// one: what it does about a place kept for a run counts on that. So does one with several
/// platforms, since a request ties its job to one of them.
async fn may_ask_beside(
    app: &Reconciler,
    pool: &Pool,
    platform: &str,
    turn: Option<usize>,
    starting: &Starting<'_>,
) -> Result<bool> {
    let demand = starting.demand;
    let without_a_request = demand
        .without_a_runner
        .iter()
        .any(|job| turn.is_none_or(|turn| job.at < turn));
    if without_a_request || !asks_for_every_job(app, pool, platform, starting).await? {
        return Ok(false);
    }
    let mut open = waiting_requests(app, pool).await?;
    open.retain(|(_, runner, _)| {
        !matches!((after(demand, runner), turn), (Some(after), Some(turn)) if after > turn)
    });
    if open.iter().any(|(_, _, for_a_run)| !for_a_run) {
        return Ok(false);
    }
    let places = pool_places(&app.database, &pool.id).await?.for_a_run;
    Ok(i64::try_from(open.len()).unwrap_or(i64::MAX) < places)
}

/// Whether the pool may have a request open for each job of its runs (#472): it is first on
/// shared machines, and `platform` is all it starts runners on.
async fn asks_for_every_job(
    app: &Reconciler,
    pool: &Pool,
    platform: &str,
    starting: &Starting<'_>,
) -> Result<bool> {
    Ok(!starting.mixed
        && targets::first_on_shared_machines(&app.database, platform).await?
        && fleet::profiles(app, &pool.id).await?.len() == 1)
}

/// Holds each platform that runs on machines only, and has none that takes work
/// now, against every turn after the first run that waits for it, before the pass
/// starts anything. The plain requests behind that run are withdrawn: a machine
/// that comes back takes the requests that wait before a pass asks for the run,
/// whose own is withdrawn meanwhile ([`clean_up`]) so that another pool can serve
/// it. A pool may not even count the run's job then
/// ([`PoolDemand::out_of_reach`]).
///
/// A run waits for such a platform when it runs the run's jobs, no platform of
/// the pool that can start a runner now does, and a machine may serve the run once it
/// is back ([`may_be_served`]).
pub(super) async fn hold_platforms_without_machines(
    app: &Reconciler,
    pool: &Pool,
    builtin_enabled: bool,
    starting: &mut Starting<'_>,
) -> Result<()> {
    let demand = starting.demand;
    let in_demand = demand.wanted.iter().enumerate();
    // Each run with the first turn behind it, and the requests there.
    let runs: Vec<(&RunTarget, usize, Vec<&str>)> = in_demand
        .filter_map(|(at, purpose)| {
            let RunnerPurpose::Run(run) = purpose else {
                return None;
            };
            let behind = demand.queued_starts.iter().filter(|start| start.after > at);
            Some((run, at + 1, behind.map(|start| &*start.runner).collect()))
        })
        .chain(demand.out_of_reach.iter().map(|waiting| {
            let behind = demand.queued_starts.iter().skip(waiting.after_starts);
            let behind = behind.map(|start| &*start.runner).collect();
            (&waiting.run, waiting.after_wanted, behind)
        }))
        .collect();
    if runs.is_empty() {
        return Ok(());
    }
    // An open platform with whether the built-in host runs it too, which needs no grant.
    let (mut dark, mut open) = (Vec::new(), Vec::new());
    for profile in fleet::profiles(app, &pool.id).await? {
        let (placement, host) = platform_placement(pool, builtin_enabled, &profile);
        let host = host && placement != targets::Placement::Machines;
        if host || targets::platform_eligible(&app.database, &profile.id).await? {
            open.push((profile, host));
        } else {
            dark.push(profile);
        }
    }
    if dark.is_empty() {
        return Ok(());
    }
    let labels = serde_json::from_str::<Vec<String>>(&pool.labels).unwrap_or_default();
    let serves = |profile: &targets::Profile, run: &RunTarget| {
        let (os, architecture) = (profile.input.execution_os, profile.input.architecture);
        targets::platform_supports_labels(os, architecture, &run.labels, &labels, false)
    };
    let queued = queued_plain_starts(app, pool).await?;
    for platform in &dark {
        let mut withdrawn = HashSet::<&str>::new();
        for (run, first, behind) in &runs {
            if !serves(platform, run)
                || !may_be_served(app, pool, &platform.id, run.repository_id).await?
            {
                continue;
            }
            let mut starts_elsewhere = false;
            for (profile, host) in &open {
                starts_elsewhere |= serves(profile, run)
                    && (*host
                        || pool.scope != "repository"
                        || targets::repository_served_now(
                            &app.database,
                            &profile.id,
                            run.repository_id,
                        )
                        .await?);
            }
            if !starts_elsewhere {
                starting.hold(&platform.id, *first);
                withdrawn.extend(behind);
            }
        }
        let withdrawn: Vec<String> = queued
            .iter()
            .filter(|(_, asked, runner)| {
                *asked == platform.id && withdrawn.contains(runner.as_str())
            })
            .map(|(request, ..)| request.clone())
            .collect();
        give_way(app, &withdrawn).await?;
    }
    Ok(())
}

/// Withdraws the requests [`requests_behind`] found. Their jobs wait again, and
/// ask for a machine once the run before them has its runner.
pub(super) async fn give_way(app: &Reconciler, behind: &[String]) -> Result<()> {
    let service = FleetService::new(app.database.clone());
    for request in behind {
        service
            .withdraw_queued(
                request,
                "earlier_run_first",
                "A workflow run with an earlier turn goes first.",
            )
            .await?;
    }
    Ok(())
}

/// The start requests for `run` that wait for a machine in other pools, for no job
/// of theirs ([`PoolDemand::waiting_elsewhere`]).
fn requests_elsewhere<'a>(demand: &'a PoolDemand, run: &RunTarget) -> Vec<&'a str> {
    demand
        .waiting_elsewhere
        .iter()
        .filter(|waiting| {
            waiting.run_id == run.run_id && waiting.label.eq_ignore_ascii_case(&run.label)
        })
        .map(|waiting| waiting.request.as_str())
        .collect()
}

/// [`requests_elsewhere`] as the JSON array the statements take that ask whether
/// the run needs a runner of this pool.
pub(super) fn elsewhere(demand: &PoolDemand, run: Option<&RunTarget>) -> Result<String> {
    let requests = run.map_or_else(Vec::new, |run| requests_elsewhere(demand, run));
    Ok(serde_json::to_string(&requests)?)
}

/// Whether the pool may start a runner for `run`. A machine's runner is a request at
/// first, and may be one beside those that wait in other pools: the first one a
/// machine takes withdraws the others. The insert asks again.
pub(super) async fn needs_runner(
    app: &Reconciler,
    demand: &PoolDemand,
    run: &RunTarget,
) -> Result<bool> {
    let elsewhere = elsewhere(demand, Some(run))?;
    Ok(
        gridops_core::per_run::run_needs_runner(&app.database, run.run_id, &run.label, &elsewhere)
            .await?,
    )
}

/// Records a new runner of the built-in host with `insert`, which records none that
/// the pool or the run has no use for, and answers whether it did. That runner
/// starts at once, so the requests of its run that wait in other pools go in the
/// same transaction, as many as the run has too many then. They stay if the runner
/// is not recorded, and one that a machine took meanwhile stays and covers the run.
pub(super) async fn record_on_host(
    app: &Reconciler,
    demand: &PoolDemand,
    run: Option<&RunTarget>,
    insert: sqlx::query::Query<'_, sqlx::Sqlite, sqlx::sqlite::SqliteArguments>,
) -> Result<bool> {
    let waiting = run.map_or_else(Vec::new, |run| requests_elsewhere(demand, run));
    let (Some(run), false) = (run, waiting.is_empty()) else {
        return Ok(insert.execute(&app.database).await?.rows_affected() > 0);
    };
    let mut tx = app.database.begin_with("BEGIN IMMEDIATE").await?;
    for request in waiting {
        let needs: bool = sqlx::query_scalar(gridops_core::per_run::RUN_NEEDS_RUNNER)
            .bind(run.run_id)
            .bind(&run.label)
            .bind("[]")
            .fetch_one(&mut *tx)
            .await?;
        if needs {
            break;
        }
        gridops_core::fleet::service::withdraw_queued_in(
            &mut tx,
            request,
            "placed_elsewhere",
            "The built-in host started another runner for the workflow run's job first.",
        )
        .await?;
    }
    let recorded = insert.execute(&mut *tx).await?.rows_affected() > 0;
    if recorded {
        tx.commit().await?;
    } else {
        tx.rollback().await?;
    }
    Ok(recorded)
}

/// The pool's start requests for plain runners that wait for a machine, the last
/// first, each with its platform and its runner.
const QUEUED_PLAIN_STARTS: &str = "SELECT request.id,request.profile_id,request.workload_id
   FROM workload_intents request JOIN runners asking ON asking.id=request.workload_id
  WHERE request.status='queued' AND request.pool_id=?
    AND asking.target_run_id IS NULL AND asking.status='starting' AND asking.deleted_at IS NULL
  ORDER BY request.created_at DESC,request.id DESC";

async fn queued_plain_starts(
    app: &Reconciler,
    pool: &Pool,
) -> Result<Vec<(String, String, String)>> {
    Ok(sqlx::query_as(QUEUED_PLAIN_STARTS)
        .bind(&pool.id)
        .fetch_all(&app.database)
        .await?)
}

/// Whether a run waits for the pool: for a place, or for a machine to take the
/// start request it has.
async fn a_run_waits(app: &Reconciler, pool: &Pool, starting: &Starting<'_>) -> Result<bool> {
    Ok(starting.coming_back.is_some()
        || sqlx::query(QUEUED_RUN_STARTS)
            .bind(&pool.id)
            .fetch_optional(&app.database)
            .await?
            .is_some())
}

/// Whether a run with an earlier turn than the plain start being made waits: for a
/// place, or for a machine to take its request. A run behind it holds no job back
/// (#432). In a pool that runs on machines only any run counts, as before.
async fn an_earlier_run_waits(
    app: &Reconciler,
    pool: &Pool,
    starting: &Starting<'_>,
) -> Result<bool> {
    if starting.coming_back.is_some() || !starting.mixed {
        return a_run_waits(app, pool, starting).await;
    }
    let requests: Vec<String> = sqlx::query_scalar(
        "SELECT request.workload_id FROM workload_intents request
           JOIN runners asking ON asking.id=request.workload_id
          WHERE request.status='queued' AND request.pool_id=? AND asking.target_run_id IS NOT NULL",
    )
    .bind(&pool.id)
    .fetch_all(&app.database)
    .await?;
    Ok(requests
        .iter()
        .any(|runner| after(starting.demand, runner).is_none_or(|after| after <= starting.at)))
}

/// A start request in the pool's line.
struct InLine {
    request: String,
    run: Option<i64>,
    /// Its place among the requests by the turns of their jobs.
    turn: usize,
    /// As [`QueuedStart::after`](gridops_core::autoscaling::QueuedStart::after).
    after: usize,
}

/// Withdraws the requests that are in line before one with an earlier turn, in a pool that
/// has one open for each job of its runs, and has them made again in their turn. The turns
/// change when a run's oldest job starts and its next ones are newer than another run's, or
/// when a plain job has waited long. With one request at a time the next start asks in its
/// turn; here those behind it asked already (#472). A run keeps one request
/// before a plain job if it is the first in line: with one at a time it would have that too,
/// unless a machine took one since the turns changed. The plain job then
/// usually waits for one more place.
pub(super) async fn keep_the_order(
    app: &Reconciler,
    pool: &Pool,
    starting: &Starting<'_>,
) -> Result<()> {
    let demand = starting.demand;
    if starting.mixed || demand.queued_starts.len() < 2 {
        return Ok(());
    }
    let turns: HashMap<&str, (usize, usize)> = demand
        .queued_starts
        .iter()
        .enumerate()
        .map(|(turn, start)| (&*start.runner, (turn, start.after)))
        .collect();
    let requests: Vec<(String, String, String, Option<i64>)> = sqlx::query_as(
        "SELECT request.id,request.workload_id,request.profile_id,asking.target_run_id
           FROM workload_intents request JOIN runners asking ON asking.id=request.workload_id
          WHERE request.status='queued' AND request.pool_id=?
            AND asking.status='starting' AND asking.deleted_at IS NULL
          ORDER BY request.created_at,request.id",
    )
    .bind(&pool.id)
    .fetch_all(&app.database)
    .await?;
    let Some((_, _, platform, _)) = requests.first() else {
        return Ok(());
    };
    if !asks_for_every_job(app, pool, platform, starting).await? {
        return Ok(());
    }
    let line: Vec<InLine> = requests
        .into_iter()
        .filter_map(|(request, runner, _, run)| {
            let (turn, after) = turns.get(&*runner).copied()?;
            Some(InLine {
                request,
                run,
                turn,
                after,
            })
        })
        .collect();
    let next_plain = demand.without_a_runner.iter().map(|job| job.at).min();
    let too_early = |(at, asking): &(usize, &InLine)| {
        let lets_plain_jobs_by = asking.run.is_some() && *at > 0;
        (lets_plain_jobs_by && next_plain.is_some_and(|plain| plain < asking.after))
            || line[at + 1..].iter().any(|behind| {
                behind.turn < asking.turn
                    && behind.run != asking.run
                    && (behind.run.is_some() || lets_plain_jobs_by)
            })
    };
    let early: Vec<usize> = line
        .iter()
        .enumerate()
        .filter(too_early)
        .map(|(at, _)| at)
        .collect();
    // The first of them gets in line again behind all others, so those that come after it
    // go too.
    let Some(first) = early
        .iter()
        .map(|at| &line[*at])
        .min_by_key(|asking| asking.turn)
    else {
        return Ok(());
    };
    let withdrawn: Vec<String> = line
        .iter()
        .enumerate()
        .filter(|(at, asking)| {
            early.contains(at) || (asking.turn > first.turn && asking.run != first.run)
        })
        .map(|(_, asking)| asking.request.clone())
        .collect();
    give_way(app, &withdrawn).await?;
    app.early.ask_again();
    Ok(())
}

/// The platforms the pool asks for no further plain runner now: those a run with
/// an earlier turn than this start waits for, and while a run waits at all,
/// those that have a plain request waiting. More than one per platform would
/// only be withdrawn for the run's own start.
///
/// A run waits for a platform too when more than one request of runs with an earlier turn is
/// open there: with one at a time, the second would wait and hold it (#472). A machine that
/// may not serve the runs would take the plain one before them.
pub(super) async fn platforms_asked(
    app: &Reconciler,
    pool: &Pool,
    starting: &Starting<'_>,
) -> Result<HashSet<String>> {
    let mut asked: HashSet<String> = starting
        .waited_for
        .keys()
        .filter(|platform| starting.waited_for_before(platform, starting.at))
        .cloned()
        .collect();
    if a_run_waits(app, pool, starting).await? {
        let queued = queued_plain_starts(app, pool).await?;
        asked.extend(queued.into_iter().map(|(_, platform, _)| platform));
        asked.extend(asked_for_by_runs(app, pool, starting).await?);
    }
    Ok(asked)
}

/// The platform for which more than one request of runs with an earlier turn than the start
/// being made is open, in a pool that has one for each job of its runs.
async fn asked_for_by_runs(
    app: &Reconciler,
    pool: &Pool,
    starting: &Starting<'_>,
) -> Result<Option<String>> {
    if starting.mixed {
        return Ok(None);
    }
    let runs: Vec<(String, String)> = sqlx::query_as(
        "SELECT request.workload_id,request.profile_id FROM workload_intents request
           JOIN runners asking ON asking.id=request.workload_id
          WHERE request.status='queued' AND request.pool_id=? AND asking.target_run_id IS NOT NULL",
    )
    .bind(&pool.id)
    .fetch_all(&app.database)
    .await?;
    let mut earlier = runs.into_iter().filter(|(runner, _)| {
        after(starting.demand, runner).is_none_or(|after| after <= starting.at)
    });
    let (Some(_), Some((_, platform))) = (earlier.next(), earlier.next()) else {
        return Ok(None);
    };
    let every = asks_for_every_job(app, pool, &platform, starting).await?;
    Ok(every.then_some(platform))
}

/// Which idle plain runners can make room for a run's runner.
#[derive(Clone, Copy)]
pub(super) enum Room<'a> {
    /// Any: the pool is at its maximum and there is room for the runner itself.
    Anywhere,
    /// Those of one provider on the built-in host, which is full of them.
    Provider(&'a str),
    /// Those on one of these machines, which have no room for another.
    Machines(&'a [String]),
}

/// Whether the first of `starts` has a place in the pool, or is to get one once it
/// is known that it can start (`starting.makes_way`). Counted again for each start:
/// one may place others too, and one that only waits for a machine takes up none.
///
/// In a full pool a warm runner may be given up for a run ([`make_place`]). Its
/// place is free at once on the built-in host, but on a machine only when the
/// machine has proved the runner gone. Until then, as after every job, the place
/// is on its way back: nothing more is given up, and no run starts, since
/// admission would refuse it. A pool that replaced a runner nobody could prove
/// gone may have to give up several, one at a time. Where every place is held by
/// a runner that can't leave, none is given up and no run waits: none comes free.
///
/// While a run waits for a place, a plain runner behind it starts only where one
/// is left besides ([`PoolPlaces::left_behind_runs`](gridops_core::PoolPlaces)):
/// a plain start counts no plain runner that is not proven gone, so by its own
/// count alone it would take the place the run waits for.
///
/// A place that a run keeps ([`KeptPlaces`]) is none for the starts behind it: they see
/// a pool that is smaller by that place ([`PoolPlaces::without`]). So one more warm
/// runner may go for them (#432).
pub(super) async fn has_place(
    app: &Reconciler,
    view: &ManagerView,
    pool: &Pool,
    builtin_enabled: bool,
    starts: &[RunnerPurpose],
    starting: &mut Starting<'_>,
) -> Result<bool> {
    let Some(purpose) = starts.first() else {
        return Ok(false);
    };
    let run = match purpose {
        RunnerPurpose::Plain => None,
        RunnerPurpose::Run(run) => Some(run),
    };
    let mut places = places_for(app, pool, run, starting).await?;
    // Once a run waits for a place, the runs after it find none either.
    if let (Some(run), Some(coming_back)) = (run, starting.coming_back) {
        if starting.kept < coming_back {
            wait_for_place(app, view, pool, builtin_enabled, run, coming_back, starting).await?;
        }
        return Ok(false);
    }
    starting.makes_way = false;
    // Beyond the desired count a runner starts only in exchange for a warm one, which
    // goes for a job ([`make_place`]). In a pool with room the desired count decides.
    if run.is_none() && starting.has_all_its_plain_runners() && places.plain > 0 {
        starting.end(purpose);
        return Ok(false);
    }
    if places.cost_a_warm_runner(run.is_some()) && starting.coming_back.is_none() {
        match make_place(app, view, pool, builtin_enabled, starts, starting).await? {
            Made::Place => starting.made_places += 1,
            Made::OnceAdmitted
                if run.is_some() || !an_earlier_run_waits(app, pool, starting).await? =>
            {
                starting.makes_way = true;
                return Ok(true);
            }
            Made::OnceAdmitted | Made::Nothing => {}
        }
        // Also when it made none: a place may have come free, or be on its way
        // back, since GitHub was asked.
        places = places_for(app, pool, run, starting).await?;
    }
    if starting.ended(purpose) {
        return Ok(false);
    }
    let Some(run) = run else {
        let free = starting.is_free_for_a_plain_start(&places)
            && (places.left_behind_runs(starting.kept) > 0
                || !an_earlier_run_waits(app, pool, starting).await?);
        if !free {
            starting.end(purpose);
        }
        return Ok(free);
    };
    if places.for_a_run > 0 {
        return Ok(true);
    }
    if places.to_come <= 0 {
        starting.end(purpose);
        return Ok(false);
    }
    wait_for_place(
        app,
        view,
        pool,
        builtin_enabled,
        run,
        places.coming_back,
        starting,
    )
    .await?;
    Ok(false)
}

/// Notes that `run` waits for a place, and keeps the next one that comes back
/// for it, if there is one. The plain requests behind the run that would take a
/// place from it are withdrawn, the last first: a machine takes requests before
/// a pass gets to ask for the run. No new ones are made while it waits
/// ([`has_place`]). A run that can't start now holds no place.
async fn wait_for_place(
    app: &Reconciler,
    view: &ManagerView,
    pool: &Pool,
    builtin_enabled: bool,
    run: &RunTarget,
    coming_back: i64,
    starting: &mut Starting<'_>,
) -> Result<()> {
    let possible = match run_start(app, view, pool, builtin_enabled, run, starting).await? {
        RunStart::Impossible => false,
        RunStart::Possible => true,
        RunStart::PossibleOnHost(provider) => {
            // Not while the place is a busy runner's: it may work for hours.
            if coming_back > 0 {
                stay_in_line(app, pool, &provider, starting).await;
            }
            host_may_admit(app, pool, &provider).await
        }
        // The first place to come free is the run's, though others are to come: a
        // request behind it that waits on a machine would take that one.
        RunStart::PossibleOnMachines {
            platform, behind, ..
        } => {
            starting.waits_for(app, &platform, run, &behind).await?;
            true
        }
    };
    if !possible {
        starting.end(&RunnerPurpose::Run(run.clone()));
        return Ok(());
    }
    keep_place(app, pool, run, coming_back, starting).await
}

/// Asks for a VM slot of the Mac for a run whose place is still to come back: a
/// pool that misses a whole pass leaves the Mac's line, and would join it again at
/// the end (#432). When it is the pool's turn already, the slot goes back at once
/// and serves the next in line.
async fn stay_in_line(app: &Reconciler, pool: &Pool, provider: &str, starting: &mut Starting<'_>) {
    if provider != "tart" || pool.macos_runtime == "native" || starting.asked_for_a_turn {
        return;
    }
    starting.asked_for_a_turn = true;
    // While another start runs there the manager answers nobody. The round stays
    // open, so no pool loses its turn meanwhile.
    let Some(_claim) = app.tart.claim() else {
        app.tart.hold_back();
        return;
    };
    // It only keeps a turn, so an error here must not end the pool's pass.
    match vm_slots_report(app).await {
        Ok(report) if tart_lane::asking_keeps_a_turn(&report, &pool.id) => {}
        Ok(_) => return,
        Err(error) => {
            tracing::debug!(error = ?error, "could not read the Mac's line");
            return;
        }
    }
    let asked = reserve_runner_capacity(
        app,
        &uuid::Uuid::new_v4().to_string(),
        &pool.id,
        provider,
        &pool.macos_runtime,
        pool.cpu_limit,
        pool.memory_limit_mb,
    )
    .await;
    match asked {
        Ok(admission) => {
            if let Some(lease) = admission.lease_id {
                release_runner_capacity(app, &lease).await;
            } else {
                starting.host_waits = admission.reason;
            }
        }
        Err(error) => {
            tracing::warn!(pool_id = %pool.id, error = ?error, "could not keep the pool's turn on the Mac");
        }
    }
}

/// The rest of [`wait_for_place`], for a run that can start.
async fn keep_place(
    app: &Reconciler,
    pool: &Pool,
    run: &RunTarget,
    coming_back: i64,
    starting: &mut Starting<'_>,
) -> Result<()> {
    starting.coming_back = Some(coming_back);
    starting.kept = coming_back.min(starting.kept + 1);
    let its_own = starting.keeps_place_for(run);
    starting.kept_has_its_own |= its_own;
    // The place kept for an earlier run is withheld from this one. While it is still on
    // its way back that run waits for it too, and it is one place all the same (#453).
    let twice = starting.kept_has_its_own && !its_own && starting.behind_the_kept_place();
    let left = pool_places(&app.database, &pool.id)
        .await?
        .without(starting.withheld - i64::from(twice))
        .left_behind_runs(starting.kept);
    let too_many = usize::try_from(-left).unwrap_or_default();
    if too_many == 0 {
        return Ok(());
    }
    let (demand, turn) = (starting.demand, starting.turn(run));
    let mut behind = Vec::new();
    for (request, _, runner) in queued_plain_starts(app, pool).await? {
        if let (Some(after), Some(turn)) = (after(demand, &runner), turn)
            && after > turn
        {
            behind.push((after, request));
        }
    }
    // Stable, so requests for one turn stay the last first.
    behind.sort_by_key(|(after, _)| std::cmp::Reverse(*after));
    let behind: Vec<String> = behind
        .into_iter()
        .take(too_many)
        .map(|(_, request)| request)
        .collect();
    give_way(app, &behind).await
}

/// What [`make_place`] did.
enum Made {
    /// A warm runner was given up.
    Place,
    /// Nothing yet: the next start, or the run behind it, is one the built-in host
    /// is asked for first. Only once that start is admitted, or a machine can take
    /// it, does a warm runner go ([`make_way`], [`make_way_on_machines`]).
    OnceAdmitted,
    Nothing,
}

/// Makes one place in a full pool for the next of `starts`. A warm plain runner is
/// given up only while a run among them can get its runner now ([`make_room`]):
/// one that can't would leave the place empty, and the warm runner would come back
/// only to be given up again. Whether the built-in host has room, or its Mac a VM
/// slot, only shows when it is asked, so there the runner goes after that. The
/// runs that can't start are what this pass starts no more of.
///
/// A plain job behind a run that keeps a place gets one too: without the kept place it
/// would have found one.
///
/// Where one can and no runner went, GitHub is asked about those that stay for
/// queued jobs ([`Lookups::look_at`]): one that is offline doesn't.
async fn make_place(
    app: &Reconciler,
    view: &ManagerView,
    pool: &Pool,
    builtin_enabled: bool,
    starts: &[RunnerPurpose],
    starting: &mut Starting<'_>,
) -> Result<Made> {
    if starting.demand.spare_plain.is_empty() && starting.demand.kept_for_older_jobs.is_empty() {
        return Ok(Made::Nothing);
    }
    let early = starting.kind == PassKind::Early;
    if starts[0] == RunnerPurpose::Plain
        && starting.withheld > 0
        && starting.job().is_some()
        && !settled_spares(app, starting.demand).await?.is_empty()
    {
        return Ok(Made::OnceAdmitted);
    }
    let mut one_can_start = false;
    for (at, purpose) in starts.iter().enumerate() {
        let RunnerPurpose::Run(run) = purpose else {
            continue;
        };
        if starting.ended(purpose) {
            continue;
        }
        let start = run_start(app, view, pool, builtin_enabled, run, starting).await?;
        let first = Some((&starts[0], starting.withheld));
        let (demand, lookups) = (starting.demand, &mut starting.lookups);
        let freed = match &start {
            RunStart::Impossible => {
                starting.end(purpose);
                continue;
            }
            // Jobs need every idle runner, as far as is known. Or this is an early
            // round, which gives up none: the run holds the place it waits for.
            _ if demand.spare_plain.is_empty() || early => Freed::Soon,
            // No runner can go at all, so no other run has a place either.
            RunStart::Possible | RunStart::PossibleOnMachines { full: None, .. } => {
                let room = Room::Anywhere;
                match make_room(app, view, pool, demand, room, first, lookups).await? {
                    Freed::None => Freed::Soon,
                    freed => freed,
                }
            }
            RunStart::PossibleOnHost(provider) => {
                // A plain start with an earlier turn takes the place. After a run
                // that can't start, this one is asked for in its own turn.
                let asks_now = at == 0
                    || (starts[0] == RunnerPurpose::Plain
                        && host_may_admit(app, pool, provider).await);
                if !asks_now {
                    continue;
                }
                let settled = settled_spares(app, demand).await?;
                // Only the Mac has a line, in which a turn is lost with an admission
                // that goes back.
                let has_a_line = provider == "tart" && pool.macos_runtime != "native";
                if settled.is_empty() {
                    Freed::Soon
                } else if at > 0
                    || !has_a_line
                    || app.kept_places.once_admitted(pool)
                    || one_is_on_the_host(app, view, pool, &settled).await?
                {
                    return Ok(Made::OnceAdmitted);
                } else {
                    // Its place comes free only once its machine has proved it
                    // gone. The host's admission can't wait for that, so the
                    // runner goes first and the run keeps the place (#432).
                    let room = Room::Anywhere;
                    match make_room(app, view, pool, demand, room, first, lookups).await? {
                        Freed::One => {
                            keep_for(app, pool, run, starting).await?;
                            Freed::One
                        }
                        Freed::Soon | Freed::None => Freed::Soon,
                    }
                }
            }
            RunStart::PossibleOnMachines {
                full: Some(machines),
                ..
            } => {
                let room = Room::Machines(machines);
                make_room(app, view, pool, demand, room, first, lookups).await?
            }
        };
        one_can_start = true;
        match freed {
            Freed::One => return Ok(Made::Place),
            // The run gets its place soon or as soon as any run, so it waits for
            // it, and no plain runner behind it takes the place meanwhile.
            Freed::Soon => break,
            // None can go, yet a place may come free at any time, and is the run's.
            Freed::None => {
                if let RunStart::PossibleOnMachines {
                    platform, behind, ..
                } = &start
                {
                    starting.waits_for(app, platform, run, behind).await?;
                }
                starting.end(purpose);
            }
        }
    }
    if one_can_start && !early {
        let kept = &starting.demand.kept_for_older_jobs;
        starting.lookups.look_at(app, pool, kept).await?;
    }
    Ok(Made::Nothing)
}

/// Gives up one of the pool's warm runners in `room` for a start that can be made
/// (`starting.makes_way`), and answers whether the start has a place now. The
/// place of a runner on a machine is free only once that is proved, so then a run
/// waits for it as in [`has_place`], and no other runner is given up meanwhile.
pub(super) async fn make_way(
    app: &Reconciler,
    view: &ManagerView,
    pool: &Pool,
    run: Option<&RunTarget>,
    room: Room<'_>,
    starting: &mut Starting<'_>,
) -> Result<bool> {
    let free = |places: &PoolPlaces, starting: &Starting<'_>| {
        if run.is_some() {
            places.for_a_run > 0
        } else {
            starting.is_free_for_a_plain_start(places)
        }
    };
    let mut places = places_for(app, pool, run, starting).await?;
    if free(&places, starting) {
        return Ok(true);
    }
    let purpose = run.map_or(RunnerPurpose::Plain, |run| RunnerPurpose::Run(run.clone()));
    let for_place = Some((&purpose, starting.withheld));
    let (demand, lookups) = (starting.demand, &mut starting.lookups);
    let gave_one_up = starting.kind == PassKind::Normal
        && places.coming_back == 0
        && make_room(app, view, pool, demand, room, for_place, lookups).await? == Freed::One;
    if gave_one_up {
        starting.made_places += 1;
    }
    places = places_for(app, pool, run, starting).await?;
    if free(&places, starting) {
        return Ok(true);
    }
    if let Some(run) = run {
        // It was a machine's, and the host is asked again once it is gone (#432).
        if gave_one_up {
            keep_for(app, pool, run, starting).await?;
        }
        keep_place(app, pool, run, places.coming_back, starting).await?;
    }
    Ok(false)
}

/// [`make_way`] for a start that goes to a machine of `profile`, and whether it may
/// go there; at once for one that has its place. As for a run ([`make_place`]), a
/// warm runner goes only if a machine can take the start then: when all of them
/// are full, only one on such a machine, and none when no machine takes work. The
/// start would wait there, and the pool be without the warm runner for nothing.
pub(super) async fn make_way_on_machines(
    app: &Reconciler,
    view: &ManagerView,
    pool: &Pool,
    profile: &targets::Profile,
    run: Option<&RunTarget>,
    starting: &mut Starting<'_>,
) -> Result<bool> {
    if !starting.makes_way {
        return Ok(true);
    }
    let (machines, has_room) = targets::platform_machines(&app.database, profile).await?;
    let room = if has_room {
        Room::Anywhere
    } else {
        Room::Machines(&machines)
    };
    make_way(app, view, pool, run, room, starting).await
}

/// The pool's plain runners no waiting job needs that are idle for certain and
/// whose place comes free once they go ([`SETTLED_RUNNERS`]), each with when it
/// was first seen running.
async fn settled_spares(app: &Reconciler, demand: &PoolDemand) -> Result<HashMap<String, i64>> {
    if demand.spare_plain.is_empty() {
        return Ok(HashMap::new());
    }
    let settled: Vec<(String, i64)> = sqlx::query_as(SETTLED_RUNNERS)
        .bind(serde_json::to_string(&demand.spare_plain)?)
        .bind(now_millis() - GRACE_MILLIS)
        .fetch_all(&app.database)
        .await?;
    Ok(settled.into_iter().collect())
}

/// Whether one of the `settled` runners is on the built-in host, where its place is
/// free as soon as it goes.
async fn one_is_on_the_host(
    app: &Reconciler,
    view: &ManagerView,
    pool: &Pool,
    settled: &HashMap<String, i64>,
) -> Result<bool> {
    Ok(runners(app, &pool.id).await?.iter().any(|runner| {
        !runner.fleet && settled.contains_key(&runner.id) && !view.out_of_sight(runner)
    }))
}

/// What [`make_room`] did.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Freed {
    /// An idle runner went.
    One,
    /// None yet, but there will be room soon: another place comes free, or an
    /// idle runner goes once GitHub has shown it listening for long enough.
    Soon,
    None,
}

/// Removes one idle plain runner that no waiting job needs, so that a run's
/// runner can have its place, and answers whether it did. `for_place` is the
/// start that has no place in the pool, with how many places are not for it
/// ([`Starting::withheld`]); none when only the host has no room for it. Only a run's own
/// runner can take its jobs, so without this a pool full of idle plain runners
/// would leave them waiting. A runner on a machine out of reach is not one of
/// them ([`SETTLED_RUNNERS`]). One on a machine goes only by GitHub's word that
/// it listens and has no job, as for any other work that waits (#405,
/// [`Lookups::give_up`]): its container may run for minutes before it connects.
pub(super) async fn make_room(
    app: &Reconciler,
    view: &ManagerView,
    pool: &Pool,
    demand: &PoolDemand,
    room: Room<'_>,
    for_place: Option<(&RunnerPurpose, i64)>,
    lookups: &mut Lookups,
) -> Result<Freed> {
    let settled = settled_spares(app, demand).await?;
    if settled.is_empty() {
        return Ok(Freed::None);
    }
    let on_machines: Vec<String> = if let Room::Machines(machines) = room {
        sqlx::query_scalar(
            "SELECT workload_id FROM workload_placements
              WHERE workload_id IN (SELECT value FROM json_each(?))
                AND host_id IN (SELECT value FROM json_each(?))",
        )
        .bind(serde_json::to_string(&settled.keys().collect::<Vec<_>>())?)
        .bind(serde_json::to_string(machines)?)
        .fetch_all(&app.database)
        .await?
    } else {
        Vec::new()
    };
    let unchanged_since = now_millis() - GRACE_MILLIS;
    let mut freed = Freed::None;
    let mut current = runners(app, &pool.id).await?;
    // One whose question hangs uses up the pass's time, so those GitHub gave no
    // answer about last time come last (#434), and so do those whose removal it did
    // not confirm (#452). Before them, those of the built-in host first: their place
    // is free at once (#432). The rest keep their order.
    current.sort_by_key(|runner| {
        (
            app.sightings.removals.failed_at(&runner.id),
            app.sightings.unanswered.failed_at(&runner.id),
            runner.fleet,
        )
    });
    for runner in current.iter().filter(|runner| {
        settled.contains_key(&runner.id)
            && runner.ci_platform == "github"
            // Another pass may just have claimed it.
            && runner.updated_at <= unchanged_since
            // [`delete_runner`] would refuse, and the claim renews its row.
            && !view.out_of_sight(runner)
            && !app.tart.starting(&runner.id)
            && match room {
                Room::Anywhere => true,
                Room::Provider(provider) => !runner.fleet && runner.provider == provider,
                Room::Machines(_) => on_machines.contains(&runner.id),
            }
    }) {
        if runner.fleet {
            let running_since = settled[&runner.id];
            if lookups.give_up(app, pool, runner, running_since).await == GivesUp::Nothing {
                if app.sightings.listens(&runner.id) {
                    freed = Freed::Soon;
                }
                continue;
            }
        }
        match claim(app, pool, runner, for_place).await? {
            Claim::Taken => {}
            Claim::Needed => continue,
            // To go on to the next runner would give up two for one place.
            Claim::Refused => return Ok(Freed::Soon),
        }
        if delete_runner(app, view, pool, runner).await? {
            return Ok(Freed::One);
        }
        release(app, runner).await?;
    }
    Ok(freed)
}

/// Takes the claim of a runner back that stays after all, since GitHub did not
/// confirm that it has no job (#452): no place is on its way, so another runner may
/// be given up at once ([`ANOTHER_RUNNER_IS_CLAIMED`]). `runner` is as it was read
/// before the claim. One that got a job meanwhile keeps the time of that.
pub(super) async fn release(app: &Reconciler, runner: &Runner) -> Result<()> {
    sqlx::query(
        "UPDATE runners SET updated_at=?
          WHERE id=? AND status=? AND busy=0 AND last_job_id IS ? AND deleted_at IS NULL",
    )
    .bind(runner.updated_at)
    .bind(&runner.id)
    .bind(&runner.status)
    .bind(runner.last_job_id)
    .execute(&app.database)
    .await?;
    Ok(())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Claim {
    Taken,
    /// A queued job needs the runner.
    Needed,
    /// The place is no longer wanted, or another pass is about to free one.
    Refused,
}

/// Claims an idle runner, so that it is removed once and not with a job it got
/// meanwhile ([`CLAIM_SETTLED_RUNNER`]), nor while a queued job needs it
/// ([`jobs_need_runner`]), nor for a place that has come free or is on its way
/// back since the pass counted: another runner left, or another pass has claimed
/// one ([`ANOTHER_RUNNER_IS_CLAIMED`]). All read under the same write lock, so
/// that two passes never give up the last runner a job needs, nor two runners
/// for one place.
async fn claim(
    app: &Reconciler,
    pool: &Pool,
    runner: &Runner,
    for_place: Option<(&RunnerPurpose, i64)>,
) -> Result<Claim> {
    let shown = app.sightings.last_shown();
    let mut transaction = app.database.begin_with("BEGIN IMMEDIATE").await?;
    let claim =
        claim_for_a_place(&mut transaction, &pool.id, &runner.id, for_place, &shown).await?;
    transaction.commit().await?;
    if claim == Claim::Taken {
        app.sightings.forget(&runner.id);
    }
    Ok(claim)
}

/// Whether another plain runner of the pool than `runner` was claimed since
/// `grace` and is still in service ([`ANOTHER_RUNNER_IS_CLAIMED`]).
pub(super) async fn another_runner_is_claimed(
    connection: &mut SqliteConnection,
    pool_id: &str,
    runner: &str,
    grace: i64,
) -> Result<bool> {
    Ok(sqlx::query_scalar(ANOTHER_RUNNER_IS_CLAIMED)
        .bind(pool_id)
        .bind(runner)
        .bind(grace)
        .fetch_one(connection)
        .await?)
}

/// The part of [`claim`] under the write lock, for which every webhook waits.
pub(super) async fn claim_for_a_place(
    connection: &mut SqliteConnection,
    pool_id: &str,
    runner: &str,
    for_place: Option<(&RunnerPurpose, i64)>,
    shown: &LastShown,
) -> Result<Claim> {
    let now = now_millis();
    let grace = now - GRACE_MILLIS;
    if another_runner_is_claimed(connection, pool_id, runner, grace).await? {
        return Ok(Claim::Refused);
    }
    if let Some((purpose, withheld)) = for_place {
        let places = pool_places(&mut *connection, pool_id)
            .await?
            .without(withheld);
        if !places.cost_a_warm_runner(*purpose != RunnerPurpose::Plain) {
            return Ok(Claim::Refused);
        }
    }
    if jobs_need_runner(connection, pool_id, runner, grace, shown).await? {
        return Ok(Claim::Needed);
    }
    let claimed = sqlx::query(CLAIM_SETTLED_RUNNER)
        .bind(runner)
        .bind(grace)
        .bind(now)
        .execute(connection)
        .await?
        .rows_affected()
        == 1;
    Ok(if claimed {
        Claim::Taken
    } else {
        Claim::Refused
    })
}
