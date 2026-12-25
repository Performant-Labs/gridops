//! Runs pools with an enabled execution profile on fleet hosts.
//!
//! Scaling decisions stay with the pool logic in `main.rs`: a fleet runner is
//! an ordinary `runners` row, so capacity counting, scale-down and GitHub
//! cleanup work unchanged. The difference is how a runner comes to exist.
//! Instead of asking the manager for a container, the reconciler submits a
//! fleet intent; admission places it on a host and the agent prepares it.
//! This module then registers the runner with GitHub, hands the agent the
//! one-time registration through a start command, follows the runner while it
//! runs, and cleans it up when it exits or is deleted.
//!
//! Fleet runner rows never get a `container_id`, so the manager-based status
//! sync leaves them alone.

use anyhow::{Context as _, Result};
use gridops_core::{
    JitRequest, RunTarget, RunnerTarget,
    fleet::{
        CiTarget, ExternalId, FleetService, Principal, SubmitIntent, WorkloadKind,
        failure::PlacementFailure,
        ids::{Generation, ProfileId, WorkloadId},
        placement::{self, Placement},
        protocol::{
            agent::{AgentOperation, LocalResourceIdentity, RunnerMode, StartRunner},
            outcomes::SuccessEvidence,
            primitives::WireTimestamp,
        },
        retry::{self, RetryOutcome},
        targets::{self, Profile, QUEUE_TIMEOUT_MILLIS},
    },
    next_runner_repository, now_millis,
    provisioning::{UnwantedRegistration, remove_registration, still_wanted},
};
use serde_json::json;
use sqlx::Row as _;

use super::{
    Pool, ProvisionAttempt, Reconciler, gitlab_lifecycle, installation_token, per_run,
    runner_registration_url,
};

/// A prepared placement whose runner could not be registered and started
/// within this long is given up and its capacity released (#130). Measured
/// from the placement's `updated_at`, which is set when it enters
/// `registering` and not touched again until it leaves that state.
pub(super) const REGISTRATION_TIMEOUT_MILLIS: i64 = 10 * 60_000;
const INSPECT_INTERVAL_MILLIS: i64 = 30_000;
/// The agent has this long to fetch registration material and start.
const START_WINDOW_MILLIS: i64 = 60_000;
/// How long the host has to act on a start command. Starts take seconds, and
/// an agent may check a command against authority it read before a 25 s long
/// poll (authority lasts 90 s and renews every 15 s), so a deadline much past
/// 30 s can outlast that authority and be refused, leaving the placement
/// uncertain and the whole host reconciling.
const START_COMMAND_DEADLINE_MILLIS: i64 = 30_000;
/// How often [`start_worker`] looks for prepared runners to start (#318).
/// A prepare's result moves its placement to `registering`; the start used
/// to wait for the next pass, about 30 s, by when newer prepares were ahead
/// of it on the machine's queue. A second keeps that wait short, and the
/// read it repeats is of the few placements waiting for a start.
pub(super) const START_WORKER_INTERVAL: std::time::Duration = std::time::Duration::from_secs(1);
/// How long [`start_worker`] leaves a placement after an attempt to register
/// and start its runner failed (#318). The first attempt is made at once; a
/// refusal that persists (a missing App permission, an outage, a secondary
/// rate limit, a name GitHub still holds, #130) would otherwise be asked
/// again every [`START_WORKER_INTERVAL`] until [`REGISTRATION_TIMEOUT_MILLIS`]
/// gives the placement up, each time with a call against the installation's
/// rate limit. Every pass still tries it as before, about every 30 s, so a
/// refused placement is asked about four times a minute, not sixty.
pub(super) const START_RETRY_INTERVAL: std::time::Duration = std::time::Duration::from_secs(15);

/// The placements whose registration and start are under way in this
/// process: [`start_prepared`] runs from [`start_worker`] and from every
/// pass, and two of them working on one placement would register its runner
/// upstream twice (an orphan runner, and `github_runner_id` overwritten).
static STARTING: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// One placement's claim on its start, given back when dropped.
struct StartClaim(String);

impl StartClaim {
    /// The claim, unless another caller holds it.
    fn take(placement: &Placement) -> Option<Self> {
        let id = placement.id.to_string();
        let mut claimed = STARTING
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if claimed.contains(&id) {
            return None;
        }
        claimed.push(id.clone());
        Some(Self(id))
    }
}

impl Drop for StartClaim {
    fn drop(&mut self) {
        STARTING
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|id| *id != self.0);
    }
}

/// When each `registering` placement's last attempt to register and start
/// its runner failed, so [`start_worker`] waits [`START_RETRY_INTERVAL`]
/// before asking again. An entry goes when its placement leaves
/// `registering`, or when an attempt no longer fails.
static REFUSED: std::sync::Mutex<std::collections::BTreeMap<String, tokio::time::Instant>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

/// The placements [`REFUSED`] holds.
struct RefusedStarts;

impl RefusedStarts {
    fn held()
    -> std::sync::MutexGuard<'static, std::collections::BTreeMap<String, tokio::time::Instant>>
    {
        REFUSED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Whether the placement's last attempt failed under
    /// [`START_RETRY_INTERVAL`] ago.
    fn waiting(placement: &Placement) -> bool {
        Self::held()
            .get(&placement.id.to_string())
            .is_some_and(|at| at.elapsed() < START_RETRY_INTERVAL)
    }

    /// Notes that an attempt on the placement failed now.
    fn refused(placement: &Placement) {
        Self::held().insert(placement.id.to_string(), tokio::time::Instant::now());
    }

    /// Forgets the placement: it left `registering`, or its attempt did not fail.
    fn clear(placement: &Placement) {
        Self::held().remove(&placement.id.to_string());
    }

    /// Forgets every placement no longer among `registering`.
    fn keep_only(registering: &[Placement]) {
        let ids: std::collections::BTreeSet<String> = registering
            .iter()
            .map(|placement| placement.id.to_string())
            .collect();
        Self::held().retain(|id, _| ids.contains(id));
    }
}

/// Whether a start step leaves a placement whose last attempt failed alone
/// for [`START_RETRY_INTERVAL`] ([`start_worker`]'s step) or tries it again
/// now (the pass's).
#[derive(Clone, Copy, PartialEq, Eq)]
enum AfterRefusal {
    Wait,
    RetryNow,
}

/// The pool's platforms that are enabled for fleet execution.
pub(super) async fn profiles(app: &Reconciler, pool_id: &str) -> Result<Vec<Profile>> {
    Ok(targets::pool_profiles(&app.database, pool_id)
        .await?
        .into_iter()
        .filter(|profile| profile.input.enabled)
        .collect())
}

/// The platform the pool's next runner should use; see
/// [`targets::choose_platform`]. The flag says whether that platform is
/// actually behind queued work.
pub(super) async fn choose_profile<'a>(
    app: &Reconciler,
    pool: &Pool,
    profiles: &'a [Profile],
) -> Result<Option<(&'a Profile, bool)>> {
    let configured = serde_json::from_str::<Vec<String>>(&pool.labels).unwrap_or_default();
    Ok(targets::choose_platform(
        &app.database,
        &pool.id,
        &configured,
        pool.queue_scale_factor,
        profiles,
    )
    .await?)
}

/// Those of `profiles` that run a job with `labels` which the pool has taken.
pub(super) fn profiles_for(pool: &Pool, profiles: &[Profile], labels: &[String]) -> Vec<Profile> {
    let configured = serde_json::from_str::<Vec<String>>(&pool.labels).unwrap_or_default();
    let mut serving = profiles.to_vec();
    serving.retain(|profile| {
        let (os, architecture) = (profile.input.execution_os, profile.input.architecture);
        targets::platform_supports_labels(os, architecture, labels, &configured, false)
    });
    serving
}

/// The platform a runner for one run should use; see [`targets::run_platform`]. In a
/// pool of repositories one that can start it now: a machine that takes work may serve
/// the run's repository, or the built-in host runs the platform and needs no grant.
/// If there is none, one that may serve it later. With more room another platform would
/// be chosen every time, for nothing (#437).
pub(super) async fn run_profile<'a>(
    app: &Reconciler,
    pool: &Pool,
    builtin_enabled: bool,
    profiles: &'a [Profile],
    run: &RunTarget,
) -> Result<Option<&'a Profile>> {
    // A pass may ask for every waiting run, and the answer reads the queue.
    if profiles.is_empty() {
        return Ok(None);
    }
    let configured = serde_json::from_str::<Vec<String>>(&pool.labels).unwrap_or_default();
    if pool.scope != "repository" {
        return Ok(
            targets::run_platform(&app.database, &pool.id, &configured, profiles, run).await?,
        );
    }
    let (mut serving, mut later) = (Vec::new(), Vec::new());
    for profile in profiles {
        let (placement, host) = super::platform_placement(pool, builtin_enabled, profile);
        if (host && placement != targets::Placement::Machines)
            || targets::repository_served_now(&app.database, &profile.id, run.repository_id).await?
        {
            serving.push(profile.clone());
        } else if per_run::may_be_served(app, pool, &profile.id, run.repository_id).await? {
            later.push(profile.clone());
        }
    }
    if serving.is_empty() {
        serving = later;
    }
    let chosen = targets::run_platform(&app.database, &pool.id, &configured, &serving, run).await?;
    Ok(chosen.and_then(|chosen| profiles.iter().find(|profile| profile.id == chosen.id)))
}

/// The repository with queued jobs counted for this platform (see
/// [`targets::platform_jobs`]), furthest behind, so a Windows runner isn't
/// registered to a repository waiting on Linux, nor an x64 runner to one an
/// arm64 machine is to serve. Repositories with prioritised jobs still waiting
/// for a runner come first, the longest-waiting first.
async fn repository_for_platform(
    app: &Reconciler,
    pool: &Pool,
    profiles: &[Profile],
    profile: &Profile,
) -> Result<Option<gridops_core::RepositoryCapacity>> {
    let configured = serde_json::from_str::<Vec<String>>(&pool.labels).unwrap_or_default();
    // Per repository: the jobs this platform runs, how many of them are
    // prioritised, and when the oldest of those was queued.
    let mut wanted = std::collections::HashMap::<i64, (i64, i64, Option<i64>)>::new();
    for job in
        targets::platform_jobs(&app.database, &pool.id, &configured, profiles, &profile.id).await?
    {
        // A plain runner can't take a job that waits for its run's own (#409).
        if job.run_label.is_some() {
            continue;
        }
        let (queued, prioritised, since) = wanted.entry(job.repository_id).or_default();
        *queued += 1;
        if job.prioritised {
            *prioritised += 1;
            *since = Some(since.map_or(job.queued_at, |since| since.min(job.queued_at)));
        }
    }
    Ok(gridops_core::repository_capacities(&app.database, &pool.id)
        .await?
        .into_iter()
        .filter_map(|mut capacity| {
            let (queued, prioritised, since) = *wanted.get(&capacity.repository_id)?;
            capacity.prioritised = prioritised;
            capacity.prioritised_since = since;
            let unmet = capacity.unmet_priority(pool.queue_scale_factor);
            Some((
                (
                    unmet.is_some(),
                    std::cmp::Reverse(unmet.unwrap_or_default()),
                    queued - capacity.active,
                    std::cmp::Reverse(capacity.repository_id),
                ),
                capacity,
            ))
        })
        .max_by_key(|(key, _)| *key)
        .map(|(_, capacity)| capacity))
}

/// Whether the built-in host can start a runner for this platform.
pub(super) fn host_serves(pool: &Pool, profile: &Profile) -> bool {
    use gridops_core::fleet::{Architecture, ExecutionOs};
    let providers = serde_json::from_str::<Vec<String>>(&pool.providers).unwrap_or_default();
    let has = |name: &str| providers.iter().any(|provider| provider == name);
    let host_arch = match profile.input.architecture {
        Architecture::X64 => "x64",
        Architecture::Arm64 => "arm64",
    };
    match profile.input.execution_os {
        ExecutionOs::Linux => has("docker") && gridops_core::runner_arch_label() == host_arch,
        ExecutionOs::Macos => has("tart") && profile.input.architecture == Architecture::Arm64,
        ExecutionOs::Windows => false,
    }
}

/// Whether a fleet machine can take this pool's next runner now, for any job or
/// for one run.
pub(super) async fn machine_ready(
    app: &Reconciler,
    pool: &Pool,
    profile: &Profile,
    run: Option<&RunTarget>,
) -> Result<bool> {
    if !targets::machine_ready(&app.database, &pool.id, &profile.id).await? {
        return Ok(false);
    }
    match run {
        // What [`provision`] asks for a run's runner.
        Some(run) => per_run::may_ask_for_a_machine(app, pool, &profile.id, run).await,
        None => Ok(true),
    }
}

/// Records a fleet runner: only if the pool may still get one (#402, and its
/// maximum) and, for a run's runner, only if the run still needs it (#409), as
/// on the built-in host. The machine's own budget is kept by admission, which
/// places the runner under the write lock. The run's requests that wait in other
/// pools for no job of theirs don't count: the first one a machine takes withdraws
/// the others (#439). Binds the runner's columns, its run and label, the pool, and
/// those requests as a JSON array.
const INSERT_FLEET_RUNNER: &str = concat!(
    "INSERT INTO runners (id,pool_id,target_repository_id,name,provider,ci_platform,gitlab_connection_id,
       os,architecture,status,ephemeral,configuration_version,runtime,created_at,updated_at,
       target_run_id,target_run_label)
     SELECT ?,?,?,?,?,?,?,?,?,'starting',?,?,?,?,?,wanted.run_id,wanted.label
       FROM (SELECT ? AS run_id,? AS label) wanted
      WHERE ",
    gridops_core::pool_takes_a_runner!("?", "wanted.run_id IS NOT NULL"),
    " AND (wanted.run_id IS NULL OR ",
    gridops_core::run_needs_runner!("wanted.run_id", "wanted.label", but_for "?"),
    ")"
);

/// Creates one fleet runner for the pool on `profile`, one of its
/// `profiles`, for any job or for one run, and tries to place it. A run asks
/// only when its request is the next one a machine of the platform would take
/// (`per_run::requests_behind`): a request no machine can take now would hold
/// back the runs behind it, and the run itself in every other pool. In a pool that is
/// first on shared machines several wait, one for each job (#472).
pub(super) async fn provision(
    app: &Reconciler,
    pool: &Pool,
    profiles: &[Profile],
    profile: &Profile,
    run: Option<&RunTarget>,
    starting: &mut per_run::Starting<'_>,
) -> Result<ProvisionAttempt> {
    if let Some(run) = run {
        let Some(behind) = per_run::requests_behind(app, pool, &profile.id, run, starting).await?
        else {
            return Ok(ProvisionAttempt::NoDemand);
        };
        per_run::give_way(app, &behind).await?;
        // This pass took the jobs of those requests for served, so it asks for none of them
        // again (#472). In any other pool they wait for this run anyway.
        if !behind.is_empty()
            && !starting.mixed
            && targets::first_on_shared_machines(&app.database, &profile.id).await?
        {
            app.early.ask_again();
        }
    }
    let asked_for = starting.asked_for(run);
    // A GitLab pool's runner is placed for its selected connection's own
    // target, never the pool's first target (#139). A run is always GitHub's, and
    // so is a job that a start is for (#432).
    let gitlab_connection = if asked_for.is_some() {
        None
    } else {
        gitlab_lifecycle::next_connection(app, &pool.id).await?
    };
    let (target_id, repository_id) = if let Some(connection) = &gitlab_connection {
        (
            gitlab_lifecycle::fleet_target(app, pool, profile, connection).await?,
            None,
        )
    } else if pool.scope == "repository" {
        let repository = if let Some((repository, _)) = asked_for {
            per_run::repository(app, repository).await?
        } else if let Some(repository) =
            repository_for_platform(app, pool, profiles, profile).await?
        {
            repository
        } else {
            next_runner_repository(&app.database, &pool.id, pool.queue_scale_factor)
                .await?
                .context("runner pool has no available repositories")?
        };
        let target = targets::ensure_target(
            &app.database,
            &CiTarget::GithubRepository {
                installation_id: external(repository.installation_id)?,
                repository_id: external(repository.repository_id)?,
            },
        )
        .await?;
        targets::link_pool_target(&app.database, &pool.id, &target).await?;
        (target, Some(repository.repository_id))
    } else {
        let target = targets::pool_targets(&app.database, &pool.id)
            .await?
            .into_iter()
            .next()
            .context("organization pool has no fleet target")?;
        (target, None)
    };
    let runner_id = uuid::Uuid::new_v4();
    let suffix = uuid::Uuid::new_v4().simple().to_string()[..8].to_owned();
    let name = format!("{}-{suffix}", pool.name);
    let docker = profile.input.runtime_kind == gridops_core::fleet::RuntimeKind::Docker;
    let ephemeral = profile.input.mode == RunnerMode::Ephemeral;
    let now = now_millis();
    // As on the built-in host: the pass loaded the pool earlier, so the insert
    // asks whether it is being deleted by now (#402).
    let recorded = sqlx::query(INSERT_FLEET_RUNNER)
        .bind(runner_id.to_string())
        .bind(&pool.id)
        .bind(repository_id)
        .bind(&name)
        .bind(if docker { "docker" } else { "tart" })
        .bind(if gitlab_connection.is_some() {
            "gitlab"
        } else {
            "github"
        })
        .bind(
            gitlab_connection
                .as_ref()
                .map(|connection| connection.id.as_str()),
        )
        .bind(match profile.input.execution_os {
            gridops_core::fleet::ExecutionOs::Linux => "linux",
            gridops_core::fleet::ExecutionOs::Macos => "macOS",
            gridops_core::fleet::ExecutionOs::Windows => "windows",
        })
        .bind(match profile.input.architecture {
            gridops_core::fleet::Architecture::X64 => "X64",
            gridops_core::fleet::Architecture::Arm64 => "ARM64",
        })
        .bind(ephemeral)
        .bind(pool.configuration_version)
        .bind(if docker { "vm" } else { "native" })
        .bind(now)
        .bind(now)
        .bind(run.map(|run| run.run_id))
        .bind(run.map(|run| run.label.as_str()))
        .bind(&pool.id)
        .bind(per_run::elsewhere(starting.demand, run)?)
        .execute(&app.database)
        .await?;
    if recorded.rows_affected() == 0 {
        return per_run::not_recorded(app, &pool.id).await;
    }
    let service = FleetService::new(app.database.clone());
    let submitted = service
        .submit_intent(
            &Principal::Reconciler,
            SubmitIntent {
                idempotency_key: format!("runner:{runner_id}"),
                pool_id: pool.id.clone(),
                profile_id: profile.id.parse::<ProfileId>()?,
                target_id: target_id.parse()?,
                workload_id: WorkloadId::try_new(runner_id)?,
                generation: Generation::new(1)?,
                kind: WorkloadKind::CiRunner,
                agent_run_id: None,
                expected_profile_revision: u64::try_from(profile.revision).ok(),
            },
        )
        .await;
    if let Err(error) = submitted {
        sqlx::query("UPDATE runners SET status='failed',failure_reason=?,updated_at=? WHERE id=?")
            .bind("Fleet placement request was rejected.")
            .bind(now_millis())
            .bind(runner_id.to_string())
            .execute(&app.database)
            .await?;
        return Err(error.into());
    }
    admit_waiting(app).await?;
    Ok(ProvisionAttempt::Provisioned)
}

/// Places the requests that wait for a machine, in their turn. Where a run is
/// concerned, a start that failed gets its replacement first (#409): that has
/// the turn of the failed request, but the room it left is already free. No
/// other failed start is looked at, so a pool without such runs is served as
/// before. A failure recorded while this runs is too late for it.
async fn admit_waiting(app: &Reconciler) -> Result<()> {
    for placement in placement::failed_before_admission(&app.database).await? {
        // Another caller may be finishing it.
        let Some(_claim) = EndClaim::take(&placement) else {
            continue;
        };
        // It stays on the finish queue: the pass takes it off.
        if let Err(error) = finish(app, &placement).await {
            tracing::warn!(placement = %placement.id, error = ?error, "could not finish fleet runner");
        }
    }
    FleetService::new(app.database.clone())
        .admit_queued(&Principal::Reconciler, 100)
        .await?;
    Ok(())
}

/// One fleet pass: admit waiting work, then move every placement forward.
pub(super) async fn tick(app: &Reconciler) -> Result<()> {
    let service = FleetService::new(app.database.clone());
    admit_waiting(app).await?;
    retire_superseded_intents(&app.database, &service).await?;
    expire_queued(app, &service).await?;
    start_registering(app, AfterRefusal::RetryNow).await?;
    for placement in
        placement::placements(&app.database, &["starting", "running", "stopped"]).await?
    {
        if let Err(error) = follow(app, &placement).await {
            tracing::warn!(placement = %placement.id, error = ?error, "could not follow fleet runner");
        }
    }
    let mut retried = false;
    // Only the ended placements with something left to do, from the finish
    // queue: the settled ones are nearly every placement ever made (#259).
    // Those that ended before the queue existed join it a batch at a time.
    if let Err(error) = placement::queue_earlier_ended_placements(&app.database).await {
        tracing::warn!(error = ?error, "could not queue earlier ended fleet placements");
    }
    for placement in placement::ended_placements_to_finish(&app.database).await? {
        // The end worker may be finishing it: it does, the pass leaves it.
        let Some(_claim) = EndClaim::take(&placement) else {
            continue;
        };
        // One placement that cannot be finished stays queued for the next
        // pass; it does not stop the others.
        match finish(app, &placement).await {
            Ok(retry) => retried |= retry,
            Err(error) => {
                tracing::warn!(placement = %placement.id, error = ?error, "could not finish fleet runner");
                continue;
            }
        }
        // A failed or cleaned placement has nothing left once finished, and
        // leaves the queue; an uncertain one is finished again until it is
        // cleaned.
        match placement::finished(&app.database, placement.id, &placement.state).await {
            // Its room was freed since the pass's first admission: the end
            // worker may have missed this one, so place what waited for it now
            // (#410).
            Ok(true) if placement.state == "cleaned" => retried = true,
            Ok(_) => {}
            Err(error) => {
                tracing::warn!(placement = %placement.id, error = ?error, "could not take a finished fleet runner off the queue");
            }
        }
    }
    if retried {
        // Place the replacements now rather than on the next pass.
        admit_waiting(app).await?;
    }
    Ok(())
}

/// Starts prepared runners on its own short schedule
/// ([`START_WORKER_INTERVAL`]), so a start goes out within about a second of
/// its prepare's result instead of on the next pass (#318). `main` spawns it
/// beside the other workers; the pass never waits for it.
pub(super) async fn start_worker(app: Reconciler) {
    loop {
        if let Err(error) = start_prepared(&app).await {
            tracing::warn!(error = ?error, "could not start prepared fleet runners");
        }
        tokio::time::sleep(START_WORKER_INTERVAL).await;
    }
}

/// How often [`end_worker`] ticks (#410). Each tick is three reads that find
/// nothing when nothing has ended; what it does it does through the
/// placement's own commands.
pub(super) const END_WORKER_INTERVAL: std::time::Duration = std::time::Duration::from_secs(1);
/// How many quick inspects a finished job gets (#410). An ephemeral runner
/// leaves within seconds of its job, so the first looks find it; ten, three
/// seconds apart, is thirty: one pass interval, where the pass's own inspect
/// takes over. A machine that does not answer is asked this often and no
/// more.
pub(super) const QUICK_RECHECKS: u32 = 10;
/// The least time between two quick inspects of one placement (#410).
pub(super) const QUICK_RECHECK_GAP_MILLIS: i64 = 3_000;
/// How many inspects may be open on one machine for the end worker to add a
/// quick one (#410). The agent runs one command at a time and delivers the one
/// with the earliest deadline first, so a prepare or a start never waits behind
/// more than this many quick looks.
const QUICK_INSPECTS_PER_HOST: i64 = 2;
/// How many placements one step of [`end_tick`] takes at most.
const END_BATCH: i64 = 20;
/// How many finished jobs [`inspect_finished`] reads at most: more than a
/// machine holds, so that a read is rarely cut short.
const HINT_BATCH: i64 = 100;
/// The same for [`clean_gone`], which reads placements that may wait out a
/// cleanup that was not issued.
const GONE_BATCH: i64 = 50;
/// How many times the end worker tries one thing on one placement (a cleanup,
/// a finish), and how far apart: what did not work (the machine refused the
/// cleanup, the open job of the runner withholds it, a finish fails) is tried
/// again by the pass, as before; the worker does not retry it every second.
pub(super) const WORKER_ATTEMPTS: u32 = 3;
const WORKER_RETRY_MILLIS: i64 = 30_000;
/// How often the end worker forgets the placements that are no longer running.
const FORGET_EVERY_MILLIS: i64 = 60_000;
static LAST_FORGOTTEN: std::sync::Mutex<i64> = std::sync::Mutex::new(0);
/// How long the end worker remembers a cleanup it issued.
const QUICK_MEMORY_MILLIS: i64 = 60 * 60_000;

/// The quick inspects each finished job has had, so that no job gets more than
/// [`QUICK_RECHECKS`] and no two are closer than [`QUICK_RECHECK_GAP_MILLIS`].
/// In memory: a restart gives each job its ten again, which is bounded and
/// harmless.
static QUICK: std::sync::Mutex<std::collections::BTreeMap<String, QuickInspects>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

#[derive(Clone, Copy)]
struct QuickInspects {
    job_id: i64,
    count: u32,
    last_at: i64,
}

impl QuickInspects {
    fn held() -> std::sync::MutexGuard<'static, std::collections::BTreeMap<String, Self>> {
        QUICK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Whether the placement's finished job may be inspected now.
    fn due(placement: &Placement, job_id: i64, now: i64) -> bool {
        Self::held()
            .get(&placement.id.to_string())
            .is_none_or(|seen| {
                seen.job_id != job_id
                    || (seen.count < QUICK_RECHECKS
                        && now - seen.last_at >= QUICK_RECHECK_GAP_MILLIS)
            })
    }

    /// Forgets the placements that are no longer `running`, at most once a
    /// minute: a finished job's looks are counted for as long as its runner is
    /// there, and not a moment less (a placement with an inspect open is not
    /// among the hints, so being listed says nothing).
    async fn forget_ended(app: &Reconciler, now: i64) -> Result<()> {
        {
            if Self::held().is_empty() {
                return Ok(());
            }
            let mut last = LAST_FORGOTTEN
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if now - *last < FORGET_EVERY_MILLIS {
                return Ok(());
            }
            *last = now;
        }
        // Of the placements it holds, those this database knows and that are
        // no longer running; one it does not know (deleted by retention) goes
        // after [`QUICK_MEMORY_MILLIS`]. One that was used in the last minute
        // stays whatever its state: the read can be a moment behind.
        let held: Vec<String> = Self::held().keys().cloned().collect();
        let states: std::collections::BTreeMap<String, String> = sqlx::query_as(
            "SELECT id,state FROM workload_placements WHERE id IN (SELECT value FROM json_each(?))",
        )
        .bind(serde_json::to_string(&held)?)
        .fetch_all(&app.database)
        .await?
        .into_iter()
        .collect();
        Self::held().retain(|id, seen| {
            let age = now - seen.last_at;
            match states.get(id) {
                Some(state) => state == "running" || age < FORGET_EVERY_MILLIS,
                None => age < QUICK_MEMORY_MILLIS,
            }
        });
        Ok(())
    }

    /// Notes that one was made now.
    fn used(placement: &Placement, job_id: i64, now: i64) {
        let mut held = Self::held();
        let seen = held.entry(placement.id.to_string()).or_insert(Self {
            job_id,
            count: 0,
            last_at: now,
        });
        if seen.job_id != job_id {
            *seen = Self {
                job_id,
                count: 0,
                last_at: now,
            };
        }
        seen.count += 1;
        seen.last_at = now;
    }
}

/// The placements whose end (their runner's cleanup, or the finish of a
/// cleaned one) is under way in this process: the pass and [`end_worker`] both
/// do that work, and two of them on one placement would issue its cleanup
/// twice. A placement has one open cleanup at a time, and the runner row's update
/// counts the exit once, but the claim keeps the second caller from doing
/// either. Like [`StartClaim`].
static ENDING: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// One placement's claim on its end, given back when dropped.
pub(super) struct EndClaim(String);

impl EndClaim {
    /// The claim, unless another caller holds it.
    pub(super) fn take(placement: &Placement) -> Option<Self> {
        let id = placement.id.to_string();
        let mut claimed = ENDING
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if claimed.contains(&id) {
            return None;
        }
        claimed.push(id.clone());
        Some(Self(id))
    }
}

impl Drop for EndClaim {
    fn drop(&mut self) {
        ENDING
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|id| *id != self.0);
    }
}

/// How often, and when last, the end worker tried each placement's cleanup and
/// finish (keyed by what it tried and the placement).
static ATTEMPTS: std::sync::Mutex<std::collections::BTreeMap<String, (u32, i64)>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

/// Whether the worker has to leave the placement's `what` for now: it has used
/// its [`WORKER_ATTEMPTS`], or the last was under [`WORKER_RETRY_MILLIS`] ago.
fn worker_waiting(what: &str, placement: &Placement, now: i64) -> bool {
    let mut tried = ATTEMPTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    tried.retain(|_, (_, at)| now - *at < QUICK_MEMORY_MILLIS);
    tried
        .get(&format!("{what}:{}", placement.id))
        .is_some_and(|(count, at)| *count >= WORKER_ATTEMPTS || now - at < WORKER_RETRY_MILLIS)
}

/// Gives back the try [`worker_tried`] noted: nothing was asked of the machine.
fn worker_refunded(what: &str, placement: &Placement) {
    let mut tried = ATTEMPTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let key = format!("{what}:{}", placement.id);
    if let Some(entry) = tried.get_mut(&key) {
        entry.0 = entry.0.saturating_sub(1);
        if entry.0 == 0 {
            tried.remove(&key);
        }
    }
}

/// Notes that the worker tried the placement's `what` now.
fn worker_tried(what: &str, placement: &Placement, now: i64) {
    let mut tried = ATTEMPTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let entry = tried
        .entry(format!("{what}:{}", placement.id))
        .or_insert((0, 0));
    *entry = (entry.0 + 1, now);
}

/// Notices, cleans and refills on its own short schedule
/// ([`END_WORKER_INTERVAL`]), so a finished runner's slot is refilled within
/// seconds, not after one to three passes (#410). `main` spawns it beside
/// [`start_worker`]; the pass never waits for it and stays the fallback for
/// everything it does.
pub(super) async fn end_worker(app: Reconciler) {
    loop {
        if let Err(error) = end_tick(&app, now_millis()).await {
            tracing::warn!(error = ?error, "could not follow the ends of fleet runners");
        }
        tokio::time::sleep(END_WORKER_INTERVAL).await;
    }
}

/// One tick of [`end_worker`] at `now`: [`inspect_finished`], [`clean_gone`]
/// and [`refill`], each reading first and doing nothing, writing nothing, when
/// the read finds nothing.
pub(super) async fn end_tick(app: &Reconciler, now: i64) -> Result<()> {
    for (step, outcome) in [
        // The cleanup first: a quick inspect issued now would be the newest, and
        // hide the answer of the one before it from this tick.
        ("clean", clean_gone(app, now).await),
        ("inspect", inspect_finished(app, now).await),
        ("refill", refill(app, now).await),
    ] {
        if let Err(error) = outcome {
            tracing::warn!(step, error = ?error, "an end worker step failed");
        }
    }
    Ok(())
}

/// Step A (#410): inspects the runner of a job that the webhook says has
/// ended, at once and again every [`QUICK_RECHECK_GAP_MILLIS`], at most
/// [`QUICK_RECHECKS`] times for the job. The webhook is only a hint to look:
/// the agent's answer decides, and the pass's own inspect is unchanged. At
/// most one inspect of a placement is open, and [`QUICK_INSPECTS_PER_HOST`]
/// on a machine.
async fn inspect_finished(app: &Reconciler, now: i64) -> Result<()> {
    let hints = placement::ended_job_hints(&app.database, now, HINT_BATCH).await?;
    QuickInspects::forget_ended(app, now).await?;
    for ended in hints {
        let placement = &ended.placement;
        if !QuickInspects::due(placement, ended.job_id, now) {
            continue;
        }
        if placement::open_inspects_on_host(&app.database, placement.host_id).await?
            >= QUICK_INSPECTS_PER_HOST
        {
            continue;
        }
        let Some(identity) = runtime_identity(app, placement).await? else {
            continue;
        };
        // A look is used up whether or not the machine takes it: a refusal or
        // a duplicate is not asked again at once.
        QuickInspects::used(placement, ended.job_id, now);
        let _ = placement::issue_command(
            &app.database,
            placement.id,
            AgentOperation::Inspect {
                expected_resource: identity,
            },
            &format!(
                "quick-inspect:{}:{}",
                placement.id,
                now / QUICK_RECHECK_GAP_MILLIS
            ),
            INSPECT_INTERVAL_MILLIS - 5_000,
        )
        .await?;
    }
    Ok(())
}

/// Step B (#410): a placement whose newest inspect the agent answered with
/// "gone" and that has no cleanup yet gets the cleanup now: what [`follow`]
/// does on the pass that finds it, through the same function.
async fn clean_gone(app: &Reconciler, now: i64) -> Result<()> {
    for placement in placement::gone_without_cleanup(&app.database, now, GONE_BATCH).await? {
        // The cheapest test first: one the worker has tried (or is waiting out)
        // costs nothing more, however long it stays in the read.
        if worker_waiting("cleanup", &placement, now) {
            continue;
        }
        let Some(_claim) = EndClaim::take(&placement) else {
            continue;
        };
        // Read again under the claim: the pass may have done it, or the
        // placement moved on.
        if !matches!(
            placement_state(app, &placement).await?.as_deref(),
            Some("running" | "stopped")
        ) || !placement::reported_gone(&app.database, placement.id, "inspect").await?
        {
            continue;
        }
        let Some(identity) = runtime_identity(app, &placement).await? else {
            continue;
        };
        worker_tried("cleanup", &placement, now);
        // An open job names the runner and the machine's newest word is no
        // longer "gone" (#421): nothing was asked of the machine, so the try
        // is not used up; the placement leaves the read until the agent says
        // "gone" again.
        if end_and_clean(app, &placement, identity, false, true).await?
            == placement::IssuedCommand::Withheld
        {
            worker_refunded("cleanup", &placement);
        }
    }
    Ok(())
}

/// Step C (#410): a placement the agent has cleaned (its capacity was
/// released by that result, nothing here releases any) is finished, and then
/// the requests that waited for its room are placed, once for the tick. After
/// them an early round asks for the runners that are still missing
/// ([`early_pass`](super::early_pass), #426). The pass's own [`tick`] wakes none:
/// its pool loop follows.
async fn refill(app: &Reconciler, now: i64) -> Result<()> {
    let mut finished = false;
    for placement in placement::cleaned_to_finish(&app.database, END_BATCH).await? {
        // Like every retry of the worker, a placement that is not finished is
        // tried [`WORKER_ATTEMPTS`] times, [`WORKER_RETRY_MILLIS`] apart, and
        // then left to the pass: a finish that keeps failing (GitHub refusing
        // the deregistration, a database error) must not be repeated every
        // second on a slow database.
        if worker_waiting("finish", &placement, now) {
            continue;
        }
        let Some(_claim) = EndClaim::take(&placement) else {
            continue;
        };
        // One that cannot be finished stays queued for the pass; it does not
        // stop the others, nor the placing of what the others freed.
        match finish_cleaned(app, &placement).await {
            Ok(true) => finished = true,
            Ok(false) => worker_tried("finish", &placement, now),
            Err(error) => {
                worker_tried("finish", &placement, now);
                tracing::warn!(placement = %placement.id, error = ?error, "could not finish fleet runner");
            }
        }
    }
    if finished {
        let admitted = admit_waiting(app).await;
        // Whoever has no request for such a place yet is asked now (#426), also
        // when that failed: nothing else says that a place came free.
        app.early.wake();
        admitted?;
    }
    Ok(())
}

/// Finishes a placement the agent cleaned and takes it off the finish queue.
/// Answers whether it did: false when the placement had moved on.
async fn finish_cleaned(app: &Reconciler, placement: &Placement) -> Result<bool> {
    if placement_state(app, placement).await?.as_deref() != Some("cleaned") {
        return Ok(false);
    }
    finish(app, placement).await?;
    Ok(placement::finished(&app.database, placement.id, &placement.state).await?)
}

/// The runtime object the placement's confirmed start reported.
async fn runtime_identity(
    app: &Reconciler,
    placement: &Placement,
) -> Result<Option<LocalResourceIdentity>> {
    Ok(
        match placement::succeeded_evidence(&app.database, placement.id, "start_runner").await? {
            Some(SuccessEvidence::RunnerStarted { local_identity, .. }) => Some(local_identity),
            _ => None,
        },
    )
}

/// [`start_worker`]'s step: registers the runner of every prepared
/// (`registering`) placement upstream and issues its start, or gives up one
/// that could not be started in time ([`expire_registering`]). A placement
/// whose last attempt failed is left for [`START_RETRY_INTERVAL`]; the pass
/// runs the same step without that wait ([`start_registering`]).
pub(super) async fn start_prepared(app: &Reconciler) -> Result<()> {
    start_registering(app, AfterRefusal::Wait).await
}

/// Registers the runner of every prepared (`registering`) placement upstream
/// and issues its start, or gives up one that could not be started in time
/// ([`expire_registering`]). Run by [`start_worker`] and by every pass; each
/// placement is claimed first ([`StartClaim`]) and read again under the
/// claim, so a runner is registered once however the two meet. A failed
/// attempt is noted ([`RefusedStarts`]) so the worker waits before the next
/// (`after_refusal`); the note goes once the placement leaves `registering`.
///
/// A start issued frees the machine's room for another prepare (admission's
/// cap on runners prepared but not started), so admission runs again then,
/// and the next runner waiting for that machine is placed without waiting
/// for the pass.
async fn start_registering(app: &Reconciler, after_refusal: AfterRefusal) -> Result<()> {
    let mut started = false;
    let registering = placement::placements(&app.database, &["registering"]).await?;
    RefusedStarts::keep_only(&registering);
    for placement in registering {
        if after_refusal == AfterRefusal::Wait && RefusedStarts::waiting(&placement) {
            continue;
        }
        let Some(_claim) = StartClaim::take(&placement) else {
            continue;
        };
        if placement_state(app, &placement).await?.as_deref() != Some("registering") {
            RefusedStarts::clear(&placement);
            continue;
        }
        let attempt = register_and_start(app, &placement).await;
        let failed = attempt.is_err();
        if let Err(error) = &attempt {
            tracing::warn!(placement = %placement.id, error = ?error, "could not start fleet runner");
        }
        if let Err(error) = expire_registering(app, &placement, attempt.err().as_ref()).await {
            tracing::warn!(placement = %placement.id, error = ?error, "could not give up fleet runner");
        }
        let left = placement_state(app, &placement).await?.as_deref() != Some("registering");
        if failed && !left {
            RefusedStarts::refused(&placement);
        } else {
            RefusedStarts::clear(&placement);
        }
        started |= left;
    }
    if started {
        admit_waiting(app).await?;
    }
    Ok(())
}

/// The placement's state now, if it still exists.
async fn placement_state(app: &Reconciler, placement: &Placement) -> Result<Option<String>> {
    Ok(
        sqlx::query_scalar("SELECT state FROM workload_placements WHERE id=?")
            .bind(placement.id.to_string())
            .fetch_optional(&app.database)
            .await?,
    )
}

/// Runners whose intent never found a host give up, so the pool can retry. The
/// time counts from the operation: a retry's intent may have the turn, and so
/// the time, of the request before it (#409).
///
/// Requests whose runner is deleted or failed go first, whatever their age:
/// nobody waits for them (#295).
async fn expire_queued(app: &Reconciler, service: &FleetService) -> Result<()> {
    // The next pass goes on where a failed one stopped. Until then such requests
    // do no harm that is worth the rest of this pass, its starts among them.
    match service.cancel_requests_of_gone_runners().await {
        Ok(0) => {}
        Ok(gone) => {
            tracing::info!(
                gone,
                "cancelled fleet start requests whose runners are gone"
            );
        }
        Err(error) => {
            tracing::warn!(error = ?error, "could not cancel the fleet start requests of runners that are gone");
        }
    }
    let stale = sqlx::query(
        "SELECT i.id,i.workload_id FROM workload_intents i JOIN runners r ON r.id=i.workload_id
           JOIN fleet_operations made ON made.id=i.id
          WHERE i.status='queued' AND made.created_at<? AND r.status='starting'",
    )
    .bind(now_millis() - QUEUE_TIMEOUT_MILLIS)
    .fetch_all(&app.database)
    .await?;
    for row in stale {
        let intent: String = row.get("id");
        if service.cancel_queued(&intent, "no_capacity").await? {
            sqlx::query(
                "UPDATE runners SET status='failed',failure_reason=?,updated_at=? WHERE id=? AND status='starting'",
            )
            .bind("No fleet host had capacity for this runner.")
            .bind(now_millis())
            .bind(row.get::<String, _>("workload_id"))
            .execute(&app.database)
            .await?;
        }
    }
    Ok(())
}

/// Gives up a placement that has been `registering` for
/// [`REGISTRATION_TIMEOUT_MILLIS`], whatever this pass's attempt returned: an
/// attempt that keeps failing, or that cannot be made at all (the machine has
/// no work authority), would otherwise hold the machine's capacity and keep
/// the runner row `starting` forever. `abandon_unstarted` refuses once a start
/// was issued and does nothing for a placement that already failed, so a
/// placement this pass started, or the GitLab rollback already failed, is
/// left alone. The pass's `finish` then fails the runner row, and the pool
/// replaces it.
async fn expire_registering(
    app: &Reconciler,
    placement: &Placement,
    last_error: Option<&anyhow::Error>,
) -> Result<()> {
    let elapsed = now_millis() - placement.updated_at;
    if elapsed < REGISTRATION_TIMEOUT_MILLIS {
        return Ok(());
    }
    let last_error = last_error.map(|error| format!("{error:#}"));
    let cause = PlacementFailure::registration_timed_out(
        elapsed,
        REGISTRATION_TIMEOUT_MILLIS,
        last_error.as_deref(),
    );
    if placement::abandon_unstarted(&app.database, placement.id, &cause).await? {
        tracing::warn!(
            placement = %placement.id,
            elapsed_ms = elapsed,
            error = last_error.as_deref().unwrap_or("no start could be issued"),
            "gave up a fleet runner that could not be registered and started in time"
        );
    }
    Ok(())
}

/// Cancels queued intents whose fleet profile was replaced. They can never
/// admit, and waiting out the queue timeout parks a runner for ten minutes
/// with a misleading reason; cancelling now fails the runner so the next
/// provisioning pass retries against the current profile.
pub(super) async fn retire_superseded_intents(
    database: &sqlx::SqlitePool,
    service: &FleetService,
) -> Result<()> {
    let superseded = sqlx::query(
        "SELECT i.id,i.workload_id FROM workload_intents i JOIN runners r ON r.id=i.workload_id
          WHERE i.status='queued' AND i.reason_code='stale_profile_revision'",
    )
    .fetch_all(database)
    .await?;
    for row in superseded {
        let intent: String = row.get("id");
        if service
            .cancel_queued(&intent, "stale_profile_revision")
            .await?
        {
            sqlx::query(
                "UPDATE runners SET status='failed',failure_reason=?,updated_at=? WHERE id=? AND status='starting'",
            )
            .bind("Fleet execution profile was replaced; provisioning again.")
            .bind(now_millis())
            .bind(row.get::<String, _>("workload_id"))
            .execute(database)
            .await?;
        }
    }
    Ok(())
}

/// The environment is prepared: register the runner upstream and start it.
async fn register_and_start(app: &Reconciler, placement: &Placement) -> Result<()> {
    if !placement::host_has_authority(&app.database, placement.id).await? {
        return Ok(());
    }
    let prepared_environment_id = placement::prepared_environment(&app.database, placement.id)
        .await?
        .context("prepared environment is missing")?;
    let prepare = placement::prepared_with(&app.database, placement.id)
        .await?
        .context("prepare command is missing")?;
    let runner = sqlx::query(
        "SELECT r.id,r.name,r.status,r.ci_platform,r.target_run_label,p.installation_id AS pool_installation,inst.account_login,p.scope,
                p.labels,EXISTS (SELECT 1 FROM runner_pool_exclusive_labels exclusive WHERE exclusive.pool_id=p.id) AS exclusive_labels,p.runner_group_id,repo.installation_id,repo.owner,repo.name AS repository
           FROM runners r JOIN runner_pools p ON p.id=r.pool_id
           JOIN installations inst ON inst.id=p.installation_id
           LEFT JOIN repositories repo ON repo.id=r.target_repository_id
          WHERE r.id=?",
    )
    .bind(&placement.workload_id)
    .fetch_optional(&app.database)
    .await?
    .context("runner row is missing")?;
    if runner.get::<String, _>("status") != "starting" {
        // Deleted before it started: abandon the placement and free its room.
        let status: String = runner.get("status");
        // An earlier attempt may have registered it and then failed to say so.
        // (A persistent runner registers itself, and never ran.)
        remove_late_registration(app, &placement.workload_id, true).await?;
        placement::abandon_unstarted(
            &app.database,
            placement.id,
            &PlacementFailure::runner_removed_before_start(&status),
        )
        .await?;
        return Ok(());
    }
    if runner.get::<String, _>("ci_platform") == "gitlab" {
        // Registered with GitLab here, where GitHub's registration is made;
        // a failed registration is rolled back and counted inside.
        let Some(material) = gitlab_lifecycle::fleet_material(app, placement).await? else {
            return Ok(());
        };
        // Deleted while it was registered, the runner is not started (#412).
        let started = if still_wanted(&app.database, &placement.workload_id, None).await? {
            start_with_material(app, placement, prepared_environment_id, prepare, &material).await
        } else {
            Err(anyhow::anyhow!("its runner was deleted meanwhile"))
        };
        if let Err(error) = started {
            gitlab_lifecycle::fleet_rollback(app, placement, &error).await?;
        }
        return Ok(());
    }
    let name: String = runner.get("name");
    let owner: Option<String> = runner.get("owner");
    let repository: Option<String> = runner.get("repository");
    let account_login: String = runner.get("account_login");
    let installation_id: i64 = runner
        .get::<Option<i64>, _>("installation_id")
        .unwrap_or_else(|| runner.get("pool_installation"));
    let token = installation_token(app, installation_id)
        .await?
        .context("GitHub App credentials are unavailable")?;
    let target = match (&owner, &repository) {
        (Some(owner), Some(repository)) => RunnerTarget::Repository { owner, repository },
        _ => RunnerTarget::Organization {
            organization: &account_login,
        },
    };
    // A runner for one run has that run's label and no other of the pool's or
    // the shared ones, so no other run's job is given to it (#409).
    let (labels, exclusive) = match runner.get::<Option<String>, _>("target_run_label") {
        Some(label) => (vec![label], true),
        None => (
            serde_json::from_str(&runner.get::<String, _>("labels")).unwrap_or_default(),
            runner.get::<bool, _>("exclusive_labels"),
        ),
    };
    let mut github_runner_id = None;
    let material = if prepare.mode == RunnerMode::Ephemeral {
        let jit = app
            .github
            .generate_jit_config(
                target,
                &token,
                &JitRequest {
                    name: name.clone(),
                    runner_group_id: runner.get("runner_group_id"),
                    labels: runner_labels(&prepare, &labels, exclusive),
                    // A Docker runner whose jobs share the host daemon needs a work folder at the same
                    // absolute path on the host, or Docker actions get empty bind mounts.
                    work_folder: gridops_core::fleet::job_work_folder(
                        &prepare.runtime_kind,
                        prepare.configuration.requires_docker_socket,
                        prepared_environment_id,
                    ),
                },
            )
            .await?;
        github_runner_id = Some(jit.runner.id);
        json!({"kind": "github_jit", "jit_config": jit.encoded_jit_config})
    } else {
        let registration = app
            .github
            .generate_registration_token(target, &token)
            .await?;
        let repository_target = sqlx::query_as::<_, (i64, i64, String, String)>(
            "SELECT id,installation_id,owner,name FROM repositories WHERE owner=? AND name=?",
        )
        .bind(owner.clone().unwrap_or_default())
        .bind(repository.clone().unwrap_or_default())
        .fetch_optional(&app.database)
        .await?
        .map(
            |(repository_id, installation_id, owner, name)| gridops_core::RepositoryCapacity {
                repository_id,
                installation_id,
                owner,
                name,
                queued: 0,
                active: 0,
                busy: 0,
                prioritised: 0,
                prioritised_since: None,
            },
        );
        json!({
            "kind": "github_registration",
            "token": registration.token,
            "url": runner_registration_url(&account_login, repository_target.as_ref()),
            "name": name,
            "labels": runner_labels(&prepare, &labels, exclusive),
            "group": null,
        })
    };
    // Deleted while GitHub registered it (#412): the machine is not asked for
    // the runner, and the registration goes, which the deletion could not find.
    // A deletion from here on finds it on the row, and the container goes by the
    // placement (`follow`), so nothing is looked at again after the start.
    if !still_wanted(&app.database, &placement.workload_id, github_runner_id).await? {
        if github_runner_id.is_some() {
            let registration = UnwantedRegistration {
                runner_id: &placement.workload_id,
                runner_name: &name,
                installation_id,
                owner: owner.as_deref().unwrap_or(&account_login),
                repository: repository.as_deref(),
                github_runner_id,
            };
            remove_registration(&app.database, &registration).await?;
        }
        placement::abandon_unstarted(
            &app.database,
            placement.id,
            &PlacementFailure::runner_removed_before_start("deleted"),
        )
        .await?;
        return Ok(());
    }
    start_with_material(
        app,
        placement,
        prepared_environment_id,
        prepare,
        &material.to_string(),
    )
    .await
}

/// Seals the runner's bootstrap `material` for the machine and issues its
/// start command.
async fn start_with_material(
    app: &Reconciler,
    placement: &Placement,
    prepared_environment_id: gridops_core::fleet::ids::PreparedEnvironmentId,
    prepare: gridops_core::fleet::protocol::agent::PrepareEnvironment,
    material: &str,
) -> Result<()> {
    let now = now_millis();
    let reference = placement::store_bootstrap(
        &app.database,
        &app.vault,
        placement.id,
        material,
        START_WINDOW_MILLIS,
    )
    .await?;
    let operation = AgentOperation::StartRunner(StartRunner {
        prepared_environment_id,
        execution_profile_id: prepare.execution_profile_id,
        profile_revision: prepare.profile_revision,
        bootstrap_reference: reference,
        bootstrap_expires_at: WireTimestamp::from_millis(now + START_WINDOW_MILLIS)?,
        resource_request: prepare.resource_request,
        allocation_ids: prepare.allocation_ids,
    });
    // A refused start (the machine lost its authority, or a placement on it
    // went uncertain since the pre-check) is logged and counted inside; the
    // placement stays `registering` and the next pass tries again.
    if placement::issue_command(
        &app.database,
        placement.id,
        operation,
        &format!("start:{}", placement.id),
        START_COMMAND_DEADLINE_MILLIS,
    )
    .await?
    .issued()
    .is_some()
    {
        placement::mark_starting(&app.database, placement.id, &placement.workload_id).await?;
    }
    Ok(())
}

/// Tracks a started runner: mark it online, check it's still running, and
/// clean it up once it exits or its runner row is deleted.
pub(super) async fn follow(app: &Reconciler, placement: &Placement) -> Result<()> {
    let runner_status: Option<String> = sqlx::query_scalar("SELECT status FROM runners WHERE id=?")
        .bind(&placement.workload_id)
        .fetch_optional(&app.database)
        .await?;
    let started =
        placement::succeeded_evidence(&app.database, placement.id, "start_runner").await?;
    let identity = match &started {
        Some(SuccessEvidence::RunnerStarted { local_identity, .. }) => Some(local_identity.clone()),
        _ => None,
    };
    if placement.state == "starting" {
        let stuck = placement::command_state(&app.database, placement.id, "start_runner")
            .await?
            .is_some_and(|(state, issued)| {
                matches!(state.as_str(), "cancelled") || issued < now_millis() - 5 * 60_000
            });
        if stuck {
            placement::set_state(&app.database, placement.id, "starting", "uncertain").await?;
        }
        return Ok(());
    }
    let Some(identity) = identity else {
        return Ok(());
    };
    if placement.state == "running" && runner_status.as_deref() == Some("starting") {
        let now = now_millis();
        sqlx::query(
            "UPDATE runners SET status='online',container_name=?,registered_at=?,last_heartbeat_at=?,updated_at=? WHERE id=? AND status='starting'",
        )
        .bind(match &identity {
            LocalResourceIdentity::Docker { object_id } => object_id.as_str().chars().take(12).collect(),
            LocalResourceIdentity::TartVm { name } => name.as_str().to_owned(),
            LocalResourceIdentity::NativeProcess { process_id, .. } => format!("pid-{}", process_id.get()),
        })
        .bind(now)
        .bind(now)
        .bind(now)
        .bind(&placement.workload_id)
        .execute(&app.database)
        .await?;
    }
    let deleted = matches!(runner_status.as_deref(), None | Some("deleted" | "failed"));
    let exited = placement::reported_gone(&app.database, placement.id, "inspect").await?;
    if deleted || exited || placement.state == "stopped" {
        // The worker may be at it: it does, the pass leaves it.
        let Some(_claim) = EndClaim::take(placement) else {
            return Ok(());
        };
        // Read again under the claim: the pass listed it a while ago, and the
        // worker may have cleaned and finished it since. A second cleanup that
        // got no answer would make a finished placement uncertain.
        if !matches!(
            placement_state(app, placement).await?.as_deref(),
            Some("running" | "stopped")
        ) {
            return Ok(());
        }
        if end_and_clean(app, placement, identity.clone(), deleted, exited).await?
            == placement::IssuedCommand::Withheld
            && placement::machine_can_be_asked(&app.database, placement.id).await?
        {
            inspect(app, placement, identity).await?;
        }
        return Ok(());
    }
    inspect(app, placement, identity).await
}

/// Asks the placement's machine whether its runner is still there, once per
/// [`INSPECT_INTERVAL_MILLIS`]. Also while a cleanup is withheld for an open
/// job (#421): "gone" is what ends that wait when the job's end was never heard.
async fn inspect(
    app: &Reconciler,
    placement: &Placement,
    identity: LocalResourceIdentity,
) -> Result<()> {
    let bucket = now_millis() / INSPECT_INTERVAL_MILLIS;
    let _ = placement::issue_command(
        &app.database,
        placement.id,
        AgentOperation::Inspect {
            expected_resource: identity,
        },
        &format!("inspect:{}:{bucket}", placement.id),
        INSPECT_INTERVAL_MILLIS - 5_000,
    )
    .await?;
    Ok(())
}

/// A runner that exited by itself, was deleted or stopped: take its row out of
/// service (once, counting the exit for a GitLab runner, #139) and ask its
/// machine to clean it up. The one place this is done, for the pass's
/// [`follow`] and for [`clean_gone`].
pub(super) async fn end_and_clean(
    app: &Reconciler,
    placement: &Placement,
    identity: LocalResourceIdentity,
    deleted: bool,
    exited: bool,
) -> Result<placement::IssuedCommand> {
    if !deleted {
        // The runner exited by itself (an ephemeral runner after its job).
        let left = sqlx::query("UPDATE runners SET status='failed',failure_reason=NULL,updated_at=? WHERE id=? AND status NOT IN ('deleted','failed')")
            .bind(now_millis())
            .bind(&placement.workload_id)
            .execute(&app.database)
            .await?
            .rows_affected()
            == 1;
        // Once per runner, when it first leaves service: a GitLab
        // runner's exit resets or counts the pool's failures (#139).
        if left {
            gitlab_lifecycle::fleet_runner_exited(app, placement, exited).await?;
        }
    }
    // Issued, a duplicate of an open one, or refused (logged and
    // counted inside); the next pass issues it again either way.
    Ok(placement::issue_command(
        &app.database,
        placement.id,
        AgentOperation::Cleanup {
            expected_resource: identity,
        },
        &format!("cleanup:{}:{}", placement.id, now_millis() / 60_000),
        55_000,
    )
    .await?)
}

/// A placement that ended: retire its runner row so the pool can replace it.
/// A runner whose start failed on its machine is first replaced by one placed
/// on another machine where possible (see [`retry::retry_failed_start`]).
/// An uncertain placement whose runtime object is known is cleaned up, which
/// proves it gone and frees its capacity. The machine keeps its work
/// authority while the placement is uncertain, so the cleanup reaches the
/// agent, even for a placement from before the machine was recovered (#316).
/// An uncertain placement with no confirmed start has no runtime object the
/// server knows. On a machine whose agent declared it cleans by placement,
/// it gets a cleanup addressed by the placement: the agent finds the object
/// from its journal and the runtime, and its `Cleaned` proof settles the
/// placement like any cleanup's (#331). On an older agent's machine nothing
/// is issued, logged or counted for it, and it waits for the administrator's
/// repair. Returns whether a failed start was retried.
async fn finish(app: &Reconciler, placement: &Placement) -> Result<bool> {
    let mut retried = false;
    if placement.state == "failed" {
        // Already failed, and its cause recorded when it did; this only frees
        // what it still holds.
        placement::abandon_unstarted(&app.database, placement.id, &PlacementFailure::unknown())
            .await?;
        // A failed retry must not keep the runner from being retired below.
        match retry::retry_failed_start(&app.database, placement.id).await {
            Ok(RetryOutcome::Retried(retry)) => {
                tracing::info!(
                    placement = %placement.id,
                    host = %placement.host_id,
                    runner = %retry.runner_id,
                    attempt = retry.attempt,
                    "fleet runner failed to start; retrying it, other machines first"
                );
                retried = true;
            }
            Ok(RetryOutcome::NotRetried(_)) => {}
            Err(error) => {
                tracing::warn!(placement = %placement.id, error = ?error, "could not retry fleet runner");
            }
        }
    }
    if placement.state == "uncertain" {
        let cleanup =
            match placement::succeeded_evidence(&app.database, placement.id, "start_runner").await?
            {
                Some(SuccessEvidence::RunnerStarted { local_identity, .. }) => {
                    Some(AgentOperation::Cleanup {
                        expected_resource: local_identity,
                    })
                }
                // Checked here so an older agent's machine sees nothing new;
                // `issue_command` checks it again in its transaction.
                _ if placement::host_cleans_by_placement(&app.database, placement.id).await? => {
                    Some(AgentOperation::CleanupPlacement)
                }
                _ => None,
            };
        if let Some(cleanup) = cleanup {
            let known = match &cleanup {
                AgentOperation::Cleanup { expected_resource } => Some(expected_resource.clone()),
                _ => None,
            };
            // Issued, a duplicate of an open one, or refused (logged and
            // counted inside); the next pass issues it again either way.
            let answer = placement::issue_command(
                &app.database,
                placement.id,
                cleanup,
                &format!("cleanup:{}:{}", placement.id, now_millis() / 60_000),
                55_000,
            )
            .await?;
            if let (placement::IssuedCommand::Withheld, Some(identity)) = (answer, known)
                && placement::machine_can_be_asked(&app.database, placement.id).await?
            {
                inspect(app, placement, identity).await?;
            }
        }
    }
    if placement.state == "cleaned" {
        // A persistent runner registers itself, some seconds after its machine
        // has said that its container runs. That is gone now, so it can't any
        // more.
        remove_late_registration(app, &placement.workload_id, false).await?;
    }
    let left = sqlx::query(
        "UPDATE runners SET status='failed',updated_at=? WHERE id=? AND status NOT IN ('deleted','failed')",
    )
    .bind(now_millis())
    .bind(&placement.workload_id)
    .execute(&app.database)
    .await?
    .rows_affected()
        == 1;
    // A GitLab runner whose placement failed counts once, when its row first
    // leaves service: by the update above, or by its retry in this call,
    // which retires it and happens once per placement. Revisiting the
    // placement counts nothing more (#139).
    // Not for a runner an administrator released with its lost machine
    // (#422): it did not fail to start, and the pool needs its replacements.
    if (left || retried)
        && placement.state == "failed"
        && !retry::released_with_lost_machine(
            &app.database,
            &placement.host_id.to_string(),
            placement.id,
        )
        .await?
    {
        gitlab_lifecycle::fleet_start_failed(app, placement).await?;
    }
    Ok(retried)
}

/// Has the GitHub registration of a deleted runner looked for once more, by the
/// runner's name (#412), if the runner is `ephemeral` or persistent as asked. The
/// deletion looked for it too. If the row names one, the deletion has removed it
/// or noted it for a retry; if it found none, one may have been made since.
async fn remove_late_registration(
    app: &Reconciler,
    runner_id: &str,
    ephemeral: bool,
) -> Result<()> {
    let deleted: Option<(String, i64, String, Option<String>)> = sqlx::query_as(
        "SELECT r.name,COALESCE(repo.installation_id,p.installation_id),
                COALESCE(repo.owner,inst.account_login),repo.name
           FROM runners r JOIN runner_pools p ON p.id=r.pool_id
           JOIN installations inst ON inst.id=p.installation_id
           LEFT JOIN repositories repo ON repo.id=r.target_repository_id
          WHERE r.id=? AND r.ephemeral=? AND r.ci_platform='github' AND r.deleted_at IS NOT NULL
            AND r.github_runner_id IS NULL",
    )
    .bind(runner_id)
    .bind(ephemeral)
    .fetch_optional(&app.database)
    .await?;
    if let Some((name, installation_id, owner, repository)) = deleted {
        let registration = UnwantedRegistration {
            runner_id,
            runner_name: &name,
            installation_id,
            owner: &owner,
            repository: repository.as_deref(),
            github_runner_id: None,
        };
        remove_registration(&app.database, &registration).await?;
    }
    Ok(())
}

/// GitHub's system labels for where the runner actually runs, then the
/// pool's own labels. They come from the placement, not from the machine
/// running the reconciler.
fn runner_labels(
    prepare: &gridops_core::fleet::protocol::agent::PrepareEnvironment,
    configured: &[String],
    exclusive: bool,
) -> Vec<String> {
    let os = match prepare.execution_os {
        gridops_core::fleet::ExecutionOs::Linux => "Linux",
        gridops_core::fleet::ExecutionOs::Macos => "macOS",
        gridops_core::fleet::ExecutionOs::Windows => "Windows",
    };
    let arch = match prepare.architecture {
        gridops_core::fleet::Architecture::X64 => "X64",
        gridops_core::fleet::Architecture::Arm64 => "ARM64",
    };
    let mut labels = vec!["self-hosted".to_owned(), os.to_owned(), arch.to_owned()];
    if !exclusive
        && matches!(
            prepare.execution_os,
            gridops_core::fleet::ExecutionOs::Linux
        )
    {
        labels.push(gridops_core::LINUX_RUNNER_LABEL.to_owned());
    }
    for label in configured {
        if !gridops_core::is_runner_system_label(label)
            && (!exclusive || !gridops_core::is_catch_all_label(label))
            && !labels
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(label))
        {
            labels.push(label.clone());
        }
    }
    labels
}

fn external(value: i64) -> Result<ExternalId> {
    Ok(ExternalId::new(u64::try_from(value)?)?)
}

// #409: the fleet insert's own guard (T-owned mount).
#[cfg(test)]
#[path = "per_run_fleet_tests.rs"]
mod per_run_tests;
