mod agent;
mod builtin_host;
// #344 (a): the daily cache-gate scan.
mod cache_gate_scan;
mod demands;
mod early_pass;
mod fleet;
// #197: the fleet health passes (#190, #191, #200, #204).
mod fleet_health_backfill;
mod fleet_health_passes;
mod fleet_health_rollup;
mod fleet_health_snapshot;
mod fleet_host_rollup;
mod gitlab_lifecycle;
mod gitlab_poll;
mod given_up;
mod per_run;
mod removals;
mod sightings;
mod tart_lane;
mod unanswered;

// #344 (a): the daily cache-gate scan.
#[cfg(test)]
mod cache_gate_scan_tests;
// #426: a replacement runner is requested without waiting for the next pass.
#[cfg(test)]
mod delete_during_start_tests;
#[cfg(test)]
mod early_pass_tests;
// #410: a finished runner's slot is refilled within seconds.
#[cfg(test)]
mod fast_refill_tests;
// #197: the fleet health tests. The contract tests are #197's whatever issue
// fills them in (D-3(e)).
#[cfg(test)]
mod fleet_finish_tests;
#[cfg(test)]
mod fleet_health_backfill_contract_tests;
#[cfg(test)]
mod fleet_health_rollup_contract_tests;
#[cfg(test)]
mod fleet_health_wiring_tests;
#[cfg(test)]
mod fleet_host_rollup_contract_tests;
#[cfg(test)]
mod gitlab_lifecycle_tests;
#[cfg(test)]
mod gitlab_poll_tests;
#[cfg(test)]
mod idle_eviction_tests;
#[cfg(test)]
mod jit_conflict_tests;
#[cfg(test)]
mod log_filter_tests;
#[cfg(test)]
mod per_run_autoscale_tests;
#[cfg(test)]
mod per_run_hosts_tests;
#[cfg(test)]
mod per_run_runner_tests;
#[cfg(test)]
mod registration_cap_tests;
#[cfg(test)]
mod snapshot_retention_tests;
#[cfg(test)]
mod start_latency_tests;
#[cfg(test)]
mod start_tests;
#[cfg(test)]
mod tart_outage_tests;

use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc,
        atomic::{AtomicI64, Ordering},
    },
    time::Duration,
};

use anyhow::{Context as _, Result, bail};
use early_pass::PassKind;
use futures_util::StreamExt as _;
use gridops_core::fleet::warm_runner;
use gridops_core::fleet_health::classifier_cache::{JobOrigin, NewJob, category_for_insert};
use gridops_core::gitlab::{GitLabApi, GitLabCredentials};
use gridops_core::idle_runner::{
    LastShown, RUNNERS_WITH_AN_OPEN_JOB, jobs_need_runner, runners_jobs_need,
};
use gridops_core::per_run::SETTLED_RUNNERS;
use gridops_core::provisioning::{
    Deregistered, UnwantedRegistration, deleted_meanwhile, deregister_idle, remove_registration,
    remove_registration_now, still_wanted,
};
use gridops_core::retention::{self, RetentionTable};
use gridops_core::{
    BitbucketClient, BitbucketRunnerTarget, Config, GitHubClient, GitHubWorkflowJob,
    GitHubWorkflowRun, JitRequest, ProviderCapacity, RepositoryCapacity, RunTarget, RunnerPurpose,
    RunnerTarget, Vault, WorkflowJobPage, WorkflowRunPage, assigned_queued_jobs,
    associate_runner_with_job, compatible_runner_provider, connect_database,
    effective_runner_labels, next_runner_provider, next_runner_repository, now_millis,
    plain_queued_jobs, provider_capacities, provider_capacity_deficit, repository_capacities,
    repository_capacity_deficit, scale_up_target,
};
use reqwest::{Method, StatusCode};
use secrecy::ExposeSecret as _;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use sqlx::{FromRow, Row as _, SqliteConnection, SqlitePool};
use tokio::io::AsyncWriteExt as _;
use tracing_subscriber::{EnvFilter, layer::SubscriberExt as _, util::SubscriberInitExt as _};

const MAX_ARCHIVED_LOG_BYTES: i64 = 100 * 1_024 * 1_024;

#[derive(Clone)]
struct Reconciler {
    config: Config,
    database: SqlitePool,
    github: GitHubClient,
    bitbucket: BitbucketClient,
    /// One GitLab client for every connection; each call takes that
    /// connection's credentials ([`gitlab_credentials`]).
    gitlab: Arc<dyn GitLabApi>,
    vault: Vault,
    http: reqwest::Client,
    /// The round of the Mac's VM slot line under way, sent with admissions
    /// so a pool waiting for a slot keeps its place in line: the start of
    /// the pass that began it, in milliseconds. A round lasts one pass, or
    /// longer while pools are held back behind a Tart start (`tart_lane`).
    pass: Arc<AtomicI64>,
    /// Tart starts, run beside the pass one at a time, and what wakes the
    /// pass early.
    tart: Arc<tart_lane::TartLane>,
    /// How GitHub showed the fleet runners it was asked about, and since when
    /// ([`evict_idle_fleet_runner`]).
    sightings: Arc<sightings::Sightings>,
    /// What each pool's demand was when this pass first asked (#405).
    demands: Arc<demands::PassDemands>,
    /// Starts replacement runners between two passes (#426).
    early: Arc<early_pass::EarlyPass>,
    /// The places pools keep for a run while the built-in host is busy (#432).
    kept_places: Arc<per_run::KeptPlaces>,
}

#[derive(Clone, Debug, FromRow)]
struct Pool {
    id: String,
    installation_id: i64,
    account_login: String,
    scope: String,
    name: String,
    state: String,
    mode: String,
    provider: String,
    providers: String,
    labels: String,
    docker_image: String,
    tart_image: String,
    /// "vm" or "native": how the macOS agent should execute this pool's runners.
    /// Ignored by the Docker provider.
    macos_runtime: String,
    desired_count: i64,
    min_count: i64,
    max_count: i64,
    cpu_limit: f64,
    memory_limit_mb: i64,
    runner_group_id: i64,
    ephemeral: bool,
    paused: bool,
    autoscaling_enabled: bool,
    /// Its runners skip the catch-all `self-hosted-linux` / `self-hosted-macos` label.
    exclusive_labels: bool,
    queue_scale_factor: i64,
    idle_timeout_minutes: i64,
    configuration_version: i64,
    provision_failure_count: i64,
    provision_retry_at: Option<i64>,
    provision_circuit_open: bool,
    /// The pool's last start was deferred (the host had no room, or the Mac
    /// no VM slot) and nothing has happened to it since: a wait reason is
    /// recorded in `runner_pool_waits`.
    wait_recorded: bool,
    /// "Choose first" (#310): taken before unmarked and last-marked pools.
    /// [`load_pools`] orders by it in SQL, so no Rust path reads it.
    #[allow(
        dead_code,
        reason = "load_pools orders by the column in SQL; the pool row carries it whole"
    )]
    choose_first: bool,
    /// "Choose last" (#310): takes only the overflow, and sheds idle runners
    /// beyond its own demand (see [`maybe_scale_down`]).
    choose_last: bool,
    /// Serves runs in order and removes the idle runners of a run that needs
    /// none (#409).
    per_run_runners: bool,
}

impl Pool {
    /// Whether the pool is pausing before its next start, after a failure,
    /// in its circuit's cool-down, or after a deferred start.
    fn retry_deferred(&self, now: i64) -> bool {
        self.provision_retry_at
            .is_some_and(|retry_at| retry_at > now)
    }
}

#[derive(Clone, Debug, FromRow)]
struct Runner {
    id: String,
    installation_id: i64,
    name: String,
    container_id: Option<String>,
    github_runner_id: Option<i64>,
    ci_platform: String,
    bitbucket_connection_id: Option<String>,
    bitbucket_runner_uuid: Option<String>,
    /// The GitLab connection a GitLab runner registered on, and the GitLab
    /// runner id it got (#139).
    gitlab_connection_id: Option<String>,
    gitlab_runner_id: Option<i64>,
    target_repository_id: Option<i64>,
    /// The one workflow run it is registered for (#409).
    target_run_id: Option<i64>,
    repository_owner: Option<String>,
    repository_name: Option<String>,
    provider: String,
    status: String,
    busy: bool,
    last_job_id: Option<i64>,
    configuration_version: i64,
    updated_at: i64,
    /// Placed by the fleet scheduler on an enrolled machine, not by the
    /// manager. Repository and provider rebalancing leaves it alone.
    fleet: bool,
}

#[derive(Debug, FromRow)]
struct BitbucketPoolConnection {
    id: String,
    workspace: String,
    workspace_uuid: String,
    access_token_key: String,
}

#[derive(Debug, FromRow)]
struct Repository {
    id: i64,
    installation_id: i64,
    owner: String,
    name: String,
    full_name: String,
}

#[derive(Debug, FromRow)]
struct PendingGitHubCleanup {
    id: String,
    installation_id: i64,
    target_owner: String,
    target_repository: Option<String>,
    github_runner_id: Option<i64>,
    runner_name: String,
    attempts: i64,
    updated_at: i64,
}

/// The runner manager's runner list, opted in to a partial list: while a
/// provider cannot be asked (the Mac sleeps) the manager still lists the
/// others and names it in `unavailableProviders`. A manager answers a caller
/// that does not opt in with the old all-or-nothing list, so a reconciler
/// that cannot tell "out of sight" from "gone" never sees a partial one. A
/// manager from before #122 ignores the parameter and fails the whole list
/// while Tart is down, and the pass is skipped as it always was (#122).
const MANAGER_RUNNER_LIST: &str = "v1/runners?partial=true";

#[derive(Debug, Deserialize)]
#[serde(from = "ListedManagerRunners")]
struct ManagerRunners {
    runners: Vec<ManagedRunner>,
    /// The `exitReason` the manager reports for an exited GitLab runner, by
    /// container or VM id (#139, D10): one of `GITLAB_EXIT_REASONS`.
    exit_reasons: HashMap<String, String>,
    unavailable_providers: Vec<String>,
    provider_errors: HashMap<String, ProviderError>,
}

/// The runner list as the manager sends it; see [`ManagerRunners`].
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListedManagerRunners {
    runners: Vec<ListedRunner>,
    /// Providers the manager could not ask for their runners (the Mac
    /// sleeps): their runners are left out of `runners`, not gone. A manager
    /// from before #122 never sends it.
    #[serde(default)]
    unavailable_providers: Vec<String>,
    /// Why each unavailable provider could not be asked. A manager from
    /// before round 2 of #122 does not send it.
    #[serde(default)]
    provider_errors: HashMap<String, ProviderError>,
}

/// One listed runner, with the `exitReason` a manager from #147 / #142 adds
/// for an exited GitLab runner; an older manager sends none.
#[derive(Debug, Deserialize)]
struct ListedRunner {
    #[serde(flatten)]
    runner: ManagedRunner,
    #[serde(default, rename = "exitReason")]
    exit_reason: Option<String>,
}

impl From<ListedManagerRunners> for ManagerRunners {
    fn from(list: ListedManagerRunners) -> Self {
        let exit_reasons = list
            .runners
            .iter()
            .filter_map(|listed| {
                listed
                    .exit_reason
                    .clone()
                    .map(|reason| (listed.runner.id.clone(), reason))
            })
            .collect();
        Self {
            runners: list
                .runners
                .into_iter()
                .map(|listed| listed.runner)
                .collect(),
            exit_reasons,
            unavailable_providers: list.unavailable_providers,
            provider_errors: list.provider_errors,
        }
    }
}

/// Why the runner manager could not ask a provider for its runners.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProviderError {
    /// `unreachable`: refused, timed out or cut off, as when the Mac sleeps;
    /// it ends by itself. `error`: the agent answered but refused the manager
    /// or sent a list that does not parse; someone has to fix it.
    #[serde(default)]
    kind: String,
    #[serde(default)]
    message: String,
    /// How long the manager waited for an agent that did not answer in time;
    /// read with [`missed_time_limit`]. Kept as it came, so that an odd value
    /// does not cost the pass the whole list. A manager from before #483
    /// never sends it.
    #[serde(default)]
    time_limit_seconds: Value,
}

/// The event a pass records once when a provider becomes unavailable, and
/// the one it records once when it answers again (`record_provider_changes`).
const PROVIDER_UNAVAILABLE_EVENT: &str = "Runner provider unavailable";
const PROVIDER_AVAILABLE_EVENT: &str = "Runner provider available again";

/// The state of a pool a pass skips because every provider it may start
/// runners with is unavailable. The next pass that reconciles it replaces it.
const PROVIDER_UNAVAILABLE_STATE: &str = "provider-unavailable";

/// How a provider is named to an operator.
fn provider_label(provider: &str) -> String {
    match provider {
        "tart" => "macOS (Tart)".to_owned(),
        "docker" => "Docker".to_owned(),
        other => other.to_owned(),
    }
}

/// What the runner manager could see in this pass: the state of each runner
/// container or VM it listed, and the providers it could not ask. A runner of
/// such a provider is out of sight, not missing, so the pass neither takes it
/// for failed nor removes it, and starts nothing with that provider (#122).
#[derive(Debug, Default)]
struct ManagerView {
    container_states: HashMap<String, String>,
    exit_reasons: HashMap<String, String>,
    unavailable_providers: HashSet<String>,
    provider_errors: HashMap<String, ProviderError>,
}

impl ManagerView {
    fn from_list(list: ManagerRunners) -> Self {
        Self {
            container_states: list
                .runners
                .into_iter()
                .map(|runner| (runner.id, runner.state))
                .collect(),
            exit_reasons: list.exit_reasons,
            unavailable_providers: list.unavailable_providers.into_iter().collect(),
            provider_errors: list.provider_errors,
        }
    }

    /// How `provider` failed: `unreachable` (refused, timed out or cut off,
    /// as when the Mac sleeps), `error` (its agent answered, but with an
    /// error), or `unknown` when the manager did not say.
    fn failure_kind(&self, provider: &str) -> &'static str {
        match self.provider_errors.get(provider) {
            Some(error) if error.kind == "unreachable" => "unreachable",
            Some(_) => "error",
            None => "unknown",
        }
    }

    /// What an operator is told about why `provider` could not be asked: a
    /// fixed message per kind of failure. It reaches pool reasons and events,
    /// which the API serves to anyone who may read the pool, so it does not
    /// pass on the manager's own words, which may name the agent's internal
    /// URL. Those go to the log (`unavailable_warning`). Only the time limit an
    /// agent missed is taken over, which is a number.
    fn unavailable_reason(&self, provider: &str) -> String {
        let label = provider_label(provider);
        let missed_limit = self
            .provider_errors
            .get(provider)
            .and_then(|error| missed_time_limit(&error.time_limit_seconds));
        match self.failure_kind(provider) {
            "unreachable" => match missed_limit {
                Some(missed) => format!("{label} provider unavailable: its agent {missed}."),
                None => format!("{label} provider unavailable: its agent cannot be reached."),
            },
            "error" => format!(
                "{label} provider unavailable: its agent answered with an error; see the runner manager's log."
            ),
            _ => format!("{label} provider unavailable: the runner manager could not ask it."),
        }
    }

    fn provider_unavailable(&self, provider: &str) -> bool {
        self.unavailable_providers.contains(provider)
    }

    /// The `exitReason` the manager listed for an exited container or VM.
    fn exit_reason(&self, container_id: &str) -> Option<&str> {
        self.exit_reasons.get(container_id).map(String::as_str)
    }

    /// A runner whose container or VM the manager could not ask about.
    fn out_of_sight(&self, runner: &Runner) -> bool {
        runner.container_id.as_ref().is_some_and(|container_id| {
            self.provider_unavailable(&runner.provider)
                && !self.container_states.contains_key(container_id)
        })
    }

    /// Whether every provider the pool may start runners with is
    /// unavailable, so there is nothing this pass can do for it.
    fn pool_unreachable(&self, pool: &Pool) -> bool {
        !self.unavailable_providers.is_empty()
            && pool_providers(pool)
                .iter()
                .all(|provider| self.provider_unavailable(provider))
    }

    /// The one warning a pass gives about the providers it could not ask,
    /// or `None` when every provider answered.
    fn unavailable_warning(&self) -> Option<String> {
        if self.unavailable_providers.is_empty() {
            return None;
        }
        let mut names = self
            .unavailable_providers
            .iter()
            .map(|provider| match self.provider_errors.get(provider) {
                Some(error) => format!(
                    "{} ({}: {})",
                    provider_label(provider),
                    error.kind,
                    error.message
                ),
                None => provider_label(provider),
            })
            .collect::<Vec<_>>();
        names.sort();
        Some(format!(
            "runner provider unavailable: {}; the runner manager could not ask it, so this pass skips the pools that need it and leaves its runners as they are",
            names.join(", ")
        ))
    }
}

/// The providers a pool may start runners with: its list, or its single
/// provider when the list is empty.
fn pool_providers(pool: &Pool) -> Vec<String> {
    let mut providers = serde_json::from_str::<Vec<String>>(&pool.providers).unwrap_or_default();
    if providers.is_empty() {
        providers.push(pool.provider.clone());
    }
    providers
}

#[derive(Debug, Deserialize)]
struct ManagedRunner {
    id: String,
    state: String,
    #[serde(default)]
    labels: HashMap<String, String>,
}

#[derive(Debug, Deserialize)]
struct CreatedRunner {
    id: String,
    name: String,
    state: String,
}

enum ProvisionAttempt {
    Provisioned,
    /// A Tart start was admitted and runs in the background; its pool's next
    /// pass records how it ended.
    Started,
    /// Another Tart start runs, so this one was not asked for (see
    /// `tart_lane`).
    HeldBack,
    /// No queued job needs another runner, or this pool can't start the one
    /// asked for now, so none was started.
    NoDemand,
    /// The provider it needs refused or held back a start earlier in this pass,
    /// so it was not asked again.
    Refused,
    /// The pool was deleted, or marked `deleting`, after this pass loaded it,
    /// so no runner was recorded or started (#402).
    PoolDeleting,
    /// The host had no safe capacity. `full_provider` names the provider whose
    /// runner budget is exhausted, so idle runners of that provider could make
    /// room. `provider` is the one that was asked, whatever its reason; `None`
    /// when none of the pool's could be reached.
    Deferred {
        reason: Option<String>,
        full_provider: Option<String>,
        provider: Option<String>,
    },
}

/// The log filter when `RUST_LOG` is unset or invalid. It admits sqlx's
/// slow-statement warnings (target `sqlx::query`, WARN) but not its
/// per-statement lines, so a statement that holds the database for 100 ms or
/// more shows in the log (#179).
fn default_log_filter() -> EnvFilter {
    EnvFilter::new("gridops_reconciler=info,sqlx::query=warn")
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::registry()
        .with(EnvFilter::try_from_default_env().unwrap_or_else(|_| default_log_filter()))
        .with(tracing_subscriber::fmt::layer())
        .init();
    let config = Config::from_env()?;
    let database = connect_database(&config).await?;
    let github = GitHubClient::new(config.clone())?;
    let bitbucket = BitbucketClient::new()?;
    let vault = Vault::from_config(&config)?;
    let reconciler = Reconciler {
        config,
        database,
        github,
        bitbucket,
        gitlab: Arc::new(gridops_core::gitlab::GitLabClient::new()?),
        vault,
        http: reqwest::Client::builder()
            .user_agent("GridOps reconciler/0.1")
            .build()?,
        pass: Arc::default(),
        tart: Arc::new(tart_lane::TartLane::new(
            Arc::default(),
            tart_lane::SLOT_WATCH_INTERVAL,
        )),
        sightings: Arc::default(),
        early: Arc::default(),
        demands: Arc::default(),
        kept_places: Arc::default(),
    };

    tracing::info!("GridOps Rust reconciler started");
    // Agent runs take minutes, so they get their own task rather than holding
    // up runner reconciliation.
    tokio::spawn(agent::worker(reconciler.clone()));
    // Syncing every repository from GitHub takes over a minute; inside the
    // pass it held up every runner waiting to be told to start.
    tokio::spawn(github_sync_worker(reconciler.clone()));
    // Polling GitLab for pending jobs a webhook may have missed; its own
    // schedule, for the same reason.
    tokio::spawn(gitlab_poll::worker(reconciler.clone()));
    tokio::spawn(watch_vm_slots(reconciler.clone()));
    // A prepared runner's start can't wait for the next pass: by then newer
    // prepares are ahead of it on its machine's queue (#318).
    tokio::spawn(fleet::start_worker(reconciler.clone()));
    // A finished runner's slot is refilled within seconds, not after one to
    // three passes (#410).
    tokio::spawn(fleet::end_worker(reconciler.clone()));
    // Where no request waited for that slot, the replacement is asked for then
    // too, not in the next pass (#426).
    tokio::spawn(early_pass::worker(reconciler.clone()));
    // Once a day, jittered: reads every recent repository's workflows from
    // GitHub, so it never runs in a pass (#344).
    tokio::spawn(cache_gate_scan::worker(reconciler.clone()));
    run_passes(reconciler).await;
    Ok(())
}

/// Runs a pass, then waits for the reconcile interval, or less when woken: a
/// Tart start ended, a macOS VM slot freed while a pool waits for one, or the
/// API asked for runners. A wake-up during a pass starts the next one as soon
/// as it ends.
async fn run_passes(reconciler: Reconciler) {
    loop {
        let elapsed = run_pass(&reconciler).await;
        let interval = setting_i64(&reconciler.database, "reconcileIntervalSeconds", 30)
            .await
            .clamp(5, 3_600);
        tokio::select! {
            () = tokio::time::sleep(Duration::from_secs(interval as u64).saturating_sub(elapsed)) => {}
            () = reconciler.tart.wake().notified() => {}
        }
    }
}

/// One pass, with what the Tart lane keeps between passes: the round of the
/// Mac's VM slot line it belongs to, and whether a pool waits in that line.
/// Answers how long it took.
async fn run_pass(reconciler: &Reconciler) -> Duration {
    let started_at = now_millis();
    reconciler.sightings.pass_begins();
    if reconciler.tart.begin_pass() {
        reconciler.pass.store(started_at, Ordering::Relaxed);
    }
    let started = std::time::Instant::now();
    if let Err(error) = reconcile(reconciler).await {
        tracing::error!(error = ?error, "reconciliation pass failed");
    }
    reconciler.tart.end_pass();
    let elapsed = started.elapsed();
    if let Err(error) = record_pass(&reconciler.database, started_at, elapsed).await {
        tracing::warn!(error = ?error, "could not record reconciliation pass duration");
    }
    elapsed
}

/// Watches the Mac's VM slots while a pool waits in the line for one, and
/// wakes the pass as soon as a slot frees, so the pool at the head of the
/// line starts at once instead of on the next scheduled pass (#95 phase 2).
/// The manager learns of a VM that stopped only from the Tart agent, so this
/// asks it every few seconds, and only while someone waits.
async fn watch_vm_slots(app: Reconciler) {
    let mut last = None;
    loop {
        tokio::time::sleep(app.tart.watch_interval()).await;
        if !app.tart.watching_slots() {
            last = None;
            continue;
        }
        match vm_slots(&app).await {
            Ok(now) => {
                if let Some(now) = now
                    && tart_lane::wake_for_slots(last, now)
                {
                    tracing::info!(
                        "a macOS VM slot freed while a pool waits for one; reconciling now"
                    );
                    app.tart.wake().notify_one();
                }
                last = now;
            }
            Err(error) => {
                tracing::debug!(error = ?error, "could not read the Mac's VM slots");
                last = None;
            }
        }
    }
}

/// Polls GitHub for workflow runs and jobs on its own schedule
/// (`githubSyncIntervalSeconds`), so a slow sync never delays a pass.
async fn github_sync_worker(app: Reconciler) {
    loop {
        if let Err(error) = maybe_sync_github(&app).await {
            tracing::warn!(error = ?error, "periodic GitHub workflow sync failed");
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

/// Runs a sync write again, up to three times a second apart, when another
/// writer held the database past its busy timeout. The GitHub sync runs beside
/// reconciler passes, so without this a long write in a pass would drop a page
/// GitHub had already sent.
async fn retry_when_busy<T, F, Fut>(mut write: F) -> Result<T>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T>>,
{
    for _ in 0..3 {
        match write().await {
            Err(error) if database_busy(&error) => {
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            result => return result,
        }
    }
    write().await
}

/// Whether the database was locked (`SQLITE_BUSY`, in any of its extended forms).
fn database_busy(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<sqlx::Error>()
        .is_some_and(gridops_core::db::sqlite_busy)
}

/// Keeps how long a pass took, for the overview.
async fn record_pass(database: &SqlitePool, started_at: i64, elapsed: Duration) -> Result<()> {
    sqlx::query("INSERT INTO reconciler_passes (started_at,duration_ms) VALUES (?,?)")
        .bind(started_at)
        .bind(i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX))
        .execute(database)
        .await?;
    Ok(())
}

/// The fleet health passes (#197), in `fleet_health_passes`' order: classify
/// new jobs (#190), roll up the hours (#191, #200), then snapshot the scores
/// (#204). Each failure is logged and the pass goes on; they run before the
/// manager is asked, so an unavailable manager never stops them.
async fn fleet_health_passes(database: &SqlitePool) {
    fleet_health_passes::run(database, now_millis(), |what, error| {
        tracing::warn!(error = ?error, "fleet health {what} failed");
    })
    .await;
}

async fn reconcile(app: &Reconciler) -> Result<()> {
    app.demands.begin_pass().await;
    if let Err(error) = retry_github_runner_cleanup(app).await {
        tracing::warn!(error = ?error, "deferred GitHub runner cleanup pass failed");
    }
    if let Err(error) = gitlab_lifecycle::maybe_sweep(app).await {
        tracing::warn!(error = ?error, "GitLab orphaned runner sweep failed");
    }
    let free_again = given_up::free_again(app).await.unwrap_or_else(|error| {
        tracing::warn!(error = ?error, "could not read whether the places of given up runners are free");
        Vec::new()
    });
    match fleet::tick(app).await {
        // What of their room is left is as free as any other from here on.
        Ok(()) => {
            for runner in free_again {
                app.sightings.given_up.forget(&runner);
            }
        }
        Err(error) => tracing::warn!(error = ?error, "fleet reconciliation pass failed"),
    }
    fleet_health_passes(&app.database).await;
    let provisioning_paused = setting_bool(&app.database, "provisioningPaused", false).await;
    let builtin_enabled = gridops_core::builtin_host::is_enabled(&app.database).await;
    if let Err(error) = gridops_core::builtin_host::sync_pool_states(&app.database).await {
        tracing::warn!(error = ?error, "could not update pools that depend on the built-in runner host");
    }
    // Whether the built-in host may be used and its budget, every pass, so a
    // manager that restarted or missed a change catches up.
    let policy =
        gridops_core::builtin_host::manager_policy(&app.database, provisioning_paused).await;
    if let Err(error) = manager_request::<Value>(app, Method::PUT, "v1/policy", Some(policy)).await
    {
        tracing::warn!(error = ?error, "could not synchronize runner provisioning policy");
    }
    let managed = match manager_request::<ManagerRunners>(
        app,
        Method::GET,
        MANAGER_RUNNER_LIST,
        None,
    )
    .await
    {
        Ok(value) => value,
        Err(error) => {
            tracing::warn!(error = ?error, "runner manager unavailable; skipping runner reconciliation");
            cleanup_retention(app).await?;
            return Ok(());
        }
    };
    // It acts only on runners the manager listed, so a provider it could not
    // ask loses nothing here.
    if let Err(error) = cleanup_orphaned_manager_containers(app, &managed.runners).await {
        tracing::warn!(error = ?error, "could not complete orphaned runner container cleanup");
    }
    let view = ManagerView::from_list(managed);
    if let Some(warning) = view.unavailable_warning() {
        tracing::warn!("{warning}");
    }
    // From here to the end of the loop no early round runs (#426).
    let gate = app.early.gate().await;
    gridops_core::fleet::limits::refresh_after_a_change(&app.database).await;
    let pools = load_pools(&app.database).await?;
    if let Err(error) = record_provider_changes(app, &view, &pools).await {
        tracing::warn!(error = ?error, "could not record a change in runner provider availability");
    }
    app.tart.retain_finished(
        &pools
            .iter()
            .map(|pool| pool.id.as_str())
            .collect::<Vec<_>>(),
    );
    for mut pool in pools {
        // Nothing to ask the provider and nothing to learn about its runners:
        // the pool keeps its state, runners and failure count until the
        // provider answers again. Said once for the pass, above.
        // A pool with fleet platforms can still run on its machines, so it
        // is reconciled; the runners and starts the provider would need are
        // left alone there.
        if view.pool_unreachable(&pool)
            && fleet::profiles(app, &pool.id)
                .await
                .is_ok_and(|profiles| profiles.is_empty())
        {
            tracing::debug!(pool_id = %pool.id, "skipping a pool whose providers are unavailable");
            show_provider_unavailable(&app.database, &view, &pool).await?;
            continue;
        }
        if pool.state == PROVIDER_UNAVAILABLE_STATE {
            end_provider_unavailable(&app.database, &mut pool).await?;
        }
        let pass = early_pass::reconcile_and_ask_again(
            app,
            &pool,
            &view,
            provisioning_paused,
            builtin_enabled,
            PassKind::Normal,
        );
        if let Err(error) = pass.await {
            tracing::error!(pool_id = %pool.id, pool = %pool.name, error = ?error, "pool reconciliation failed");
            system_event(
                app,
                Some(&pool.id),
                "error",
                "Pool reconciliation failed",
                &error.to_string(),
                json!({}),
            )
            .await?;
        }
    }
    drop(gate);
    cleanup_retention(app).await?;
    prune_agent_logs(app).await;
    sqlx::query("DELETE FROM oauth_states WHERE expires_at < ?")
        .bind(now_millis())
        .execute(&app.database)
        .await?;
    sqlx::query("DELETE FROM github_app_manifest_states WHERE expires_at < ?")
        .bind(now_millis())
        .execute(&app.database)
        .await?;
    sqlx::query("DELETE FROM ai_oauth_attempts WHERE expires_at < ?")
        .bind(now_millis())
        .execute(&app.database)
        .await?;
    sqlx::query("DELETE FROM sessions WHERE expires_at < ?")
        .bind(now_millis())
        .execute(&app.database)
        .await?;
    Ok(())
}

/// Records a provider becoming unavailable, answering again, and failing in
/// another way while it stays unavailable (unreachable, then answering with an
/// error, or the reverse), once each: on the pass that sees the change, not
/// on every pass it lasts. Each is written into the events of every pool that
/// may start runners with the provider, with its `pool_id`, since the API
/// shows a user the events of the pools they can see; a pool that does not
/// need the provider is not told. What was last recorded for each pool is
/// read back from the events, so a reconciler restart neither repeats nor
/// misses one.
async fn record_provider_changes(
    app: &Reconciler,
    view: &ManagerView,
    pools: &[Pool],
) -> Result<()> {
    let recorded = sqlx::query_as::<_, (String, String, String)>(
        "SELECT pool_id,event,metadata FROM runner_events
         WHERE runner_id IS NULL AND pool_id IS NOT NULL AND event IN (?,?)
         ORDER BY created_at DESC,rowid DESC",
    )
    .bind(PROVIDER_UNAVAILABLE_EVENT)
    .bind(PROVIDER_AVAILABLE_EVENT)
    .fetch_all(&app.database)
    .await?;
    // The latest event per pool and provider: the kind of failure it is
    // recorded as unavailable with, or `None` when recorded as available.
    let mut latest = HashMap::<(String, String), Option<String>>::new();
    for (pool_id, event, metadata) in recorded {
        let metadata = serde_json::from_str::<Value>(&metadata).unwrap_or_default();
        let Some(provider) = metadata.get("provider").and_then(Value::as_str) else {
            continue;
        };
        latest
            .entry((pool_id, provider.to_owned()))
            .or_insert_with(|| {
                (event == PROVIDER_UNAVAILABLE_EVENT).then(|| {
                    metadata
                        .get("kind")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned()
                })
            });
    }
    for pool in pools {
        let mut providers = pool_providers(pool);
        providers.sort();
        providers.dedup();
        for provider in providers {
            let recorded = latest
                .get(&(pool.id.clone(), provider.clone()))
                .cloned()
                .flatten();
            if view.provider_unavailable(&provider) {
                let kind = view.failure_kind(&provider);
                if recorded.as_deref() == Some(kind) {
                    continue;
                }
                system_event(
                    app,
                    Some(&pool.id),
                    if kind == "unreachable" {
                        "warning"
                    } else {
                        "error"
                    },
                    PROVIDER_UNAVAILABLE_EVENT,
                    &format!(
                        "{} GridOps starts no runners with it, and leaves its runners as they are, until it answers.",
                        view.unavailable_reason(&provider)
                    ),
                    json!({ "provider": provider, "kind": kind }),
                )
                .await?;
            } else if recorded.is_some() {
                system_event(
                    app,
                    Some(&pool.id),
                    "info",
                    PROVIDER_AVAILABLE_EVENT,
                    &format!(
                        "{} provider available again: the runner manager can ask its agent, and the pool is reconciled as usual.",
                        provider_label(&provider)
                    ),
                    json!({ "provider": provider }),
                )
                .await?;
            }
        }
    }
    Ok(())
}

/// Shows a pool the pass skips as unable to run for now, rather than in the
/// state it last had, as if all were well, and keeps why (which provider, and
/// how it failed) as the pool's reason, which follows a change in how it
/// fails. A paused pool stays paused: the operator's own block says more.
async fn show_provider_unavailable(
    database: &SqlitePool,
    view: &ManagerView,
    pool: &Pool,
) -> Result<()> {
    if pool.paused {
        return Ok(());
    }
    if pool.state != PROVIDER_UNAVAILABLE_STATE {
        sqlx::query(
            "UPDATE runner_pools SET state=?,updated_at=? WHERE id=? AND state!='deleting'",
        )
        .bind(PROVIDER_UNAVAILABLE_STATE)
        .bind(now_millis())
        .bind(&pool.id)
        .execute(database)
        .await?;
    }
    let mut providers = pool_providers(pool);
    providers.sort();
    providers.dedup();
    let reason = providers
        .iter()
        .filter(|provider| view.provider_unavailable(provider))
        .map(|provider| view.unavailable_reason(provider))
        .collect::<Vec<_>>()
        .join(" ");
    set_pool_wait_reason(database, &pool.id, Some(&reason)).await
}

/// Ends the outage for a pool skipped in an earlier pass whose provider
/// answers again, before it is reconciled. The reason kept while it was
/// skipped (`show_provider_unavailable`) is the outage's, not a deferred
/// start's, so it is cleared and does not count as a wait recorded: a pool
/// that was in its backoff is back in `backoff`, not `waiting` with a reason
/// saying the provider cannot be reached.
async fn end_provider_unavailable(database: &SqlitePool, pool: &mut Pool) -> Result<()> {
    set_pool_wait_reason(database, &pool.id, None).await?;
    pool.wait_recorded = false;
    Ok(())
}

/// The reconciler's one `Pool` query, shared by [`load_pools`] and
/// [`load_pool`]: pools that are not being deleted.
macro_rules! pool_query {
    () => {
        r#"SELECT p.id,p.installation_id,i.account_login,p.scope,p.name,p.state,p.mode,p.provider,p.providers,p.labels,p.docker_image,p.tart_image,p.macos_runtime,p.desired_count,p.min_count,
          p.max_count,CAST(p.cpu_limit AS REAL) AS cpu_limit,p.memory_limit_mb,
          p.runner_group_id,p.ephemeral,p.paused,
          p.autoscaling_enabled,EXISTS (SELECT 1 FROM runner_pool_exclusive_labels exclusive WHERE exclusive.pool_id=p.id) AS exclusive_labels,p.queue_scale_factor,p.idle_timeout_minutes,p.configuration_version,
          p.provision_failure_count,p.provision_retry_at,p.provision_circuit_open,
          EXISTS(SELECT 1 FROM runner_pool_waits w WHERE w.pool_id=p.id) AS wait_recorded,
          p.choose_first,p.choose_last,p.per_run_runners FROM runner_pools p
          JOIN installations i ON i.id=p.installation_id
          WHERE p.state != 'deleting'"#
    };
}

/// Every pool, in the order a pass reconciles them: pools that are first on
/// shared machines (#461) before the others; among each, "Choose first" pools,
/// then unmarked, then "Choose last" (#310), each oldest first, so a pass
/// raises the pools that should take work before their overflow.
async fn load_pools(database: &SqlitePool) -> Result<Vec<Pool>> {
    Ok(sqlx::query_as::<_, Pool>(concat!(
        pool_query!(),
        " ORDER BY ",
        gridops_core::pool_is_first_on_shared_machines!("p.id"),
        " DESC,",
        gridops_core::pool_choice_tier!("p"),
        ",p.created_at,p.id"
    ))
    .fetch_all(database)
    .await?)
}

/// The pool as it is now, for a failure count or reset made mid-pass (#139);
/// `None` once it is gone or being deleted.
async fn load_pool(database: &SqlitePool, pool_id: &str) -> Result<Option<Pool>> {
    Ok(
        sqlx::query_as::<_, Pool>(concat!(pool_query!(), " AND p.id=?"))
            .bind(pool_id)
            .fetch_optional(database)
            .await?,
    )
}

/// Brings one pool to what it should have. An early round (`kind`, #426) starts
/// what is missing by the same rules, and leaves to the pass whatever removes a
/// runner, asks GitHub or the runner manager, or records the pass.
async fn reconcile_pool(
    app: &Reconciler,
    pool: &Pool,
    view: &ManagerView,
    provisioning_paused: bool,
    builtin_enabled: bool,
    kind: PassKind,
) -> Result<()> {
    let is_pass = kind == PassKind::Normal;
    // A round's `view` is empty: it says nothing about the runners on the host.
    let known_runners = if is_pass {
        runners(app, &pool.id).await?
    } else {
        Vec::new()
    };
    // A GitLab runner leaving service counts towards, or resets, the pool's
    // provisioning circuit (#139); the rest of the pass then uses the pool
    // as that left it.
    let mut circuit_changed = false;
    for runner in &known_runners {
        // Not listed because the manager could not ask, not because it is
        // gone: it keeps the status it had.
        if view.out_of_sight(runner) {
            continue;
        }
        if let Some(container_id) = &runner.container_id {
            let docker_state = view
                .container_states
                .get(container_id)
                .map(String::as_str)
                .unwrap_or("missing");
            let status = match docker_state {
                "running" if runner.busy => "busy",
                "running" => "online",
                "paused" => "paused",
                "exited" | "dead" if runner.status == "stopped" => "stopped",
                "exited" | "dead" | "missing" => "failed",
                value => value,
            };
            if runner.ci_platform == "gitlab" && status == "failed" {
                let exit = gitlab_lifecycle::Exit::from_exit_reason(view.exit_reason(container_id));
                circuit_changed |=
                    gitlab_lifecycle::runner_exited(app, &pool.id, runner, exit).await?;
            }
            let heartbeat = now_millis();
            sqlx::query(
                "UPDATE runners SET status=?,last_heartbeat_at=?,updated_at=CASE WHEN status<>? THEN ? ELSE updated_at END WHERE id=? AND deleted_at IS NULL",
            )
                .bind(status)
                .bind(heartbeat)
                .bind(status)
                .bind(heartbeat)
                .bind(&runner.id)
                .execute(&app.database)
                .await?;
        }
    }
    // The state the pool started the pass in, for the host-off event below.
    let entry_state = pool.state.clone();
    let reloaded;
    let pool = if circuit_changed {
        reloaded = load_pool(&app.database, &pool.id).await?;
        match &reloaded {
            Some(pool) => pool,
            None => return Ok(()),
        }
    } else {
        pool
    };

    let mut cleaned_up = 0;
    if is_pass {
        cleaned_up = per_run::clean_up(app, view, pool, builtin_enabled).await?;
        let failed = runners(app, &pool.id)
            .await?
            .into_iter()
            .filter(|runner| runner.status == "failed")
            .collect::<Vec<_>>();
        for runner in &failed {
            delete_runner(app, view, pool, runner).await?;
        }
    }

    // With the built-in host off, idle runners on it are wound down; busy ones
    // finish their job first. Nothing replaces them there.
    let mut retired = 0;
    if is_pass && !builtin_enabled {
        let mut on_it = runners(app, &pool.id).await?;
        on_it.retain(|runner| {
            !per_run::is_for_a_run(runner) && builtin_host::retire_when_off(builtin_enabled, runner)
        });
        on_it.sort_by_key(|runner| app.sightings.removals.failed_at(&runner.id));
        for runner in &on_it {
            if delete_runner(app, view, pool, runner).await? {
                retired += 1;
            }
        }
    }
    // A pool that only uses Docker and has no fleet platform has nowhere to
    // run while the host is off.
    let host_blocked = !builtin_enabled
        && gridops_core::builtin_host::depends_on_host(&app.database, &pool.id).await?;
    if host_blocked && entry_state != gridops_core::builtin_host::POOL_STATE && !pool.paused {
        system_event(
            app,
            Some(&pool.id),
            "warning",
            "Cannot run: built-in runner host is off",
            gridops_core::builtin_host::POOL_REASON,
            json!({ "code": gridops_core::builtin_host::DISABLED_CODE }),
        )
        .await?;
    }

    let retry_deferred = pool.retry_deferred(now_millis());
    // An open circuit carries a cool-down in `provision_retry_at`; once it
    // passes, one attempt probes whether the cause has cleared.
    let provisioning_blocked = provisioning_paused || retry_deferred || host_blocked;
    let current = runners(app, &pool.id).await?;
    let mut rotated = 0;
    // A runner out of sight (its provider could not be asked) is skipped
    // before one is chosen, here and wherever a pass picks runners to remove:
    // `delete_runner` would refuse it, and picking it would stop the pass
    // from acting on the runners it can see (#122).
    if is_pass
        && !provisioning_blocked
        && let Some(stale) = current
            .iter()
            .filter(|runner| {
                runner.ci_platform != "bitbucket"
                && !runner.busy
                // It serves one run and goes when that is done; it may have
                // accepted a job already (#409).
                && !per_run::is_for_a_run(runner)
                && runner_needs_update(pool, runner)
                && !view.out_of_sight(runner)
            })
            // One GitHub fails about does not keep the others (#452).
            .min_by_key(|runner| app.sightings.removals.failed_at(&runner.id))
    {
        if delete_runner(app, view, pool, stale).await? {
            rotated = 1;
        }
    }

    // The pool's desired count is of its plain runners. Those for one run share
    // the pool's maximum and are started and removed besides (#409).
    let current = per_run::plain(&runners(app, &pool.id).await?);
    let demand = app
        .demands
        .fresh(
            &app.database,
            &pool.id,
            pool.queue_scale_factor,
            &app.sightings.last_shown(),
        )
        .await?;
    if !provisioning_blocked {
        maybe_scale_up(app, pool, &current).await?;
    }
    if is_pass {
        maybe_scale_down(app, pool, &current).await?;
    }
    let Some(desired) =
        sqlx::query_scalar::<_, i64>("SELECT desired_count FROM runner_pools WHERE id=?")
            .bind(&pool.id)
            .fetch_optional(&app.database)
            .await?
    else {
        // Its deletion finished during this pass.
        return Ok(());
    };
    let desired = if pool.paused {
        0
    } else {
        desired.clamp(pool.min_count, pool.max_count)
    };
    let mut rebalanced = if provisioning_blocked || !is_pass {
        0
    } else {
        rebalance_repository_capacity(app, view, pool, desired).await?
    };
    let mut refreshed = runners(app, &pool.id).await?;
    let plain_active = |runners: &[Runner]| {
        runners
            .iter()
            .filter(|runner| !per_run::is_for_a_run(runner) && active_status(&runner.status))
            .count()
    };
    let mixed = starts_on_the_host(app, pool, builtin_enabled).await?;
    let mut turns = Vec::new();
    let mut starts = Vec::new();
    let lacks = |count: i64| {
        usize::try_from(count)
            .unwrap_or_default()
            .saturating_sub(plain_active(&refreshed))
    };
    let (missing, below_minimum) = (lacks(desired), lacks(pool.min_count));
    if !provisioning_blocked && !pool.paused {
        (turns, starts) = per_run::starts(&demand, missing, mixed).into_iter().unzip();
    }
    let runs_wait = starts
        .iter()
        .any(|purpose| matches!(purpose, RunnerPurpose::Run(_)));
    let mut provisioned = 0;
    let mut removed = cleaned_up;
    let mut capacity_deferred = false;
    let mut held_back = false;
    let mut starting = per_run::Starting::new(&demand, kind, mixed, missing, below_minimum);
    starting.for_each_job = usize::try_from(pool.queue_scale_factor).unwrap_or(1);
    starting.kept_place = per_run::kept_place(app, view, pool, builtin_enabled, &demand).await?;
    starting.in_use = app.kept_places.in_use(pool);
    let kept = starts.iter().position(|purpose| {
        matches!(purpose, RunnerPurpose::Run(run) if starting.kept_place.as_ref() == Some(run))
    });
    starting.kept_turn = kept.map(|at| turns[at]);
    if !provisioning_blocked && !pool.paused {
        per_run::hold_platforms_without_machines(app, pool, builtin_enabled, &mut starting).await?;
        per_run::free_the_kept_place(app, pool, &starting).await?;
        per_run::keep_the_order(app, pool, &starting).await?;
    }
    // The deferral this pass records, once, however many starts were refused.
    let mut refusal: Option<Refusal> = None;
    // A Tart start that ran beside an earlier pass is recorded now, as the
    // pass that started it would have recorded it (`tart_lane`).
    let finished = if is_pass {
        app.tart.take_finished(&pool.id)
    } else {
        None
    };
    match finished {
        None => {}
        Some(tart_lane::Finished::Provisioned) => provisioned += 1,
        Some(tart_lane::Finished::Deferred {
            reason,
            full_provider,
        }) => {
            note_line_wait(app, reason.as_deref(), full_provider.as_deref());
            refusal = Some(Refusal {
                reason,
                full_provider,
            });
            starting.refused.insert("tart".to_owned());
            // A pool of plain runners starts none after a deferred start; one
            // that runs wait for goes on without the Mac (#409).
            if !runs_wait {
                starts.clear();
            }
        }
        Some(tart_lane::Finished::Failed { error, counts }) => {
            if counts {
                record_provision_failure(&app.database, pool).await?;
            }
            return Err(error);
        }
    }
    // While a GitLab pool's circuit is open, its half-open probe is one start:
    // a start the manager or a machine accepts proves nothing about the
    // registration, which only the runner's exit or refusal shows (#139).
    let single_probe = pool.provision_circuit_open
        && gridops_core::fleet::targets::is_gitlab_pool(&app.database, &pool.id).await?;
    let mut any_started = false;
    let mut failure = None;
    // A start that can't be made now ends only those with the same need
    // (`per_run`, "What a start stands for"): the jobs behind it go on.
    for (at, purpose) in starts.iter().enumerate() {
        starting.at = turns[at];
        if starting.ended(purpose) {
            continue;
        }
        let attempt = start_next(
            app,
            view,
            pool,
            builtin_enabled,
            &starts[at..],
            &mut starting,
            &mut rebalanced,
        )
        .await;
        let attempt = match attempt {
            Ok(Some(attempt)) => attempt,
            Ok(None) => continue,
            // It ends the pass, which first records what was deferred before it.
            Err(error) => {
                failure = Some(error);
                break;
            }
        };
        if matches!(
            attempt,
            ProvisionAttempt::Provisioned | ProvisionAttempt::Started
        ) {
            per_run::made(app, pool, purpose, &mut starting);
        }
        match attempt {
            ProvisionAttempt::Provisioned => {
                provisioned += 1;
                any_started = true;
            }
            // Counted when it ends, by the pass that records it.
            ProvisionAttempt::Started => any_started = true,
            ProvisionAttempt::HeldBack => {
                held_back = true;
                starting.refused.insert("tart".to_owned());
                starting.end(purpose);
            }
            ProvisionAttempt::NoDemand | ProvisionAttempt::Refused => {
                starting.end(purpose);
            }
            // What is left of the pool belongs to its deletion.
            ProvisionAttempt::PoolDeleting => {
                tracing::info!(pool_id = %pool.id, "started no runner: the pool is being deleted");
                return Ok(());
            }
            ProvisionAttempt::Deferred {
                reason,
                full_provider,
                provider,
            } => {
                note_line_wait(app, reason.as_deref(), full_provider.as_deref());
                let waits_for_room = full_provider.is_some()
                    || in_tart_line(reason.as_deref(), full_provider.as_deref());
                per_run::host_refused(app, pool, purpose, waits_for_room, &mut starting);
                starting.refused.extend(provider);
                starting.end(purpose);
                Refusal {
                    reason,
                    full_provider,
                }
                .note(&mut refusal);
            }
        }
        if single_probe && any_started {
            break;
        }
    }
    if any_started {
        // A start asked for just now may wait for a machine, with a job behind
        // it: an eviction later in this pass has to see it (#405).
        app.demands.forget(&pool.id).await;
    }
    // The pool also waits in the Mac's line while one of its places comes back.
    let reason = starting.host_waits.take();
    if reason.is_some() {
        let full_provider = host_capacity_exhausted(reason.as_deref()).then(|| "tart".to_owned());
        note_line_wait(app, reason.as_deref(), full_provider.as_deref());
        Refusal {
            reason,
            full_provider,
        }
        .note(&mut refusal);
    }
    if starting.made_places > 0 {
        rebalanced += starting.made_places;
        refreshed = runners(app, &pool.id).await?;
    }
    if let Some(Refusal {
        reason,
        full_provider,
    }) = &refusal
    {
        let (reason, full_provider) = (reason.as_deref(), full_provider.as_deref());
        // A failure that counted has set the pool's state and its own pause.
        let failed = match &failure {
            Some(_) => load_pool(&app.database, &pool.id)
                .await?
                .filter(|now| now.provision_failure_count > pool.provision_failure_count),
            None => None,
        };
        if let Some(failed) = failed {
            tell_pool_waits(&app.database, pool, reason, failed.provision_retry_at).await?;
        } else if runs_wait && any_started {
            // The pause before the pool asks again would hold back the
            // platforms that do start.
            let wait = PoolWait {
                retry_after_ms: None,
                ..pool_wait(reason, full_provider)
            };
            record_pool_wait(&app.database, pool, reason, &wait).await?;
        } else {
            defer_pool_capacity(&app.database, pool, reason, full_provider).await?;
        }
        capacity_deferred = true;
    }
    if let Some(error) = failure {
        return Err(error);
    }
    let mut active = refreshed
        .iter()
        .filter(|runner| !per_run::is_for_a_run(runner) && active_status(&runner.status))
        .collect::<Vec<_>>();
    active.sort_by_key(|runner| app.sightings.removals.failed_at(&runner.id));
    if is_pass && active.len() > desired as usize {
        let excess = active.len() - desired as usize;
        // A smaller pool loses its idle runners at once, however new they are,
        // but not one with a job whose own row does not say so yet (#405).
        let ids = active.iter().map(|runner| &runner.id).collect::<Vec<_>>();
        let with_job: Vec<String> = sqlx::query_scalar(RUNNERS_WITH_AN_OPEN_JOB)
            .bind(serde_json::to_string(&ids)?)
            // No runner is too new: only what an open job names counts.
            .bind(i64::MAX)
            .fetch_all(&app.database)
            .await?;
        for runner in active
            .into_iter()
            .filter(|runner| {
                runner.ci_platform != "bitbucket"
                    && !runner.busy
                    && !with_job.contains(&runner.id)
                    && !view.out_of_sight(runner)
            })
            .take(excess)
        {
            if delete_runner(app, view, pool, runner).await? {
                removed += 1;
            }
        }
    }
    let a_run_waits = demand
        .wanted
        .iter()
        .any(|purpose| matches!(purpose, RunnerPurpose::Run(_)));
    // One place costs one warm runner: a pass that gave one up for a run gives
    // up no other (#409).
    let may_give_one_up = is_pass && !provisioning_blocked && starting.made_places == 0;
    let gave_one_up = may_give_one_up
        && evict_idle_fleet_runner(app, view, pool, &mut starting.lookups, a_run_waits).await?;
    if gave_one_up {
        removed += 1;
    }
    if is_pass {
        let marked = unanswered::marked(&app.database, &pool.id).await?;
        // Also when nothing waits here any more: a marked runner counts again as soon
        // as GitHub answers about it (#434).
        starting.lookups.look_at(app, pool, &marked).await?;
    }
    if may_give_one_up && !gave_one_up && unanswered::let_one_go(app, view, pool).await? {
        removed += 1;
        per_run::keep_for_the_first_run(app, view, pool, builtin_enabled, &mut starting).await?;
    }
    let final_runners = runners(app, &pool.id).await?;
    let desired = desired.saturating_add(per_run::active_for_runs(&final_runners));
    let active_count = final_runners
        .iter()
        .filter(|runner| active_status(&runner.status))
        .count();
    let unconfirmed = final_runners
        .iter()
        .filter(|runner| {
            active_status(&runner.status)
                && !runner.busy
                && !per_run::is_for_a_run(runner)
                && app.sightings.removals.failed_at(&runner.id).is_some()
        })
        .count();
    let outdated_count = final_runners
        .iter()
        .filter(|runner| runner_needs_update(pool, runner))
        .count();
    let mut outcome = PassOutcome {
        provisioning_paused,
        host_blocked,
        capacity_deferred,
        retry_deferred,
        held_back,
        outdated: outdated_count,
        unconfirmed,
        active: active_count,
        desired: usize::try_from(desired).unwrap_or_default(),
        ..PassOutcome::for_pool(pool, now_millis())
    };
    // A start that succeeded in this pass cleared the pool's circuit and
    // failures after the pass loaded the pool, so a probe that works shows
    // the pool as it is now, not `blocked` or `backoff` for one pass more.
    if provisioned > 0 {
        let (circuit_open, failure_count, retry_at) = sqlx::query_as::<_, (bool, i64, Option<i64>)>(
            "SELECT provision_circuit_open,provision_failure_count,provision_retry_at FROM runner_pools WHERE id=?",
        )
        .bind(&pool.id)
        .fetch_one(&app.database)
        .await?;
        outcome.circuit_open = circuit_open;
        outcome.failure_count = failure_count;
        outcome.retry_deferred = retry_at.is_some_and(|retry_at| retry_at > now_millis());
    }
    let state = pool_state(&outcome);
    if is_pass {
        finish_pool_pass(&app.database, &pool.id, state).await?;
        record_capacity_sample(app, pool, &final_runners).await?;
    } else if load_pool(&app.database, &pool.id)
        .await?
        .is_some_and(|now| now.state != state)
    {
        finish_pool_pass(&app.database, &pool.id, state).await?;
    }
    if provisioned > 0 || removed > 0 || rotated > 0 || rebalanced > 0 || retired > 0 {
        system_event(
            app,
            Some(&pool.id),
            "info",
            "Pool reconciled",
            &format!("Provisioned {provisioned}, removed {removed}, rotated {rotated}, rebalanced {rebalanced}, retired from the built-in host {retired}, active {active_count}"),
            json!({ "desired": desired, "active": active_count, "provisioned": provisioned, "removed": removed, "rotated": rotated, "rebalanced": rebalanced, "retiredFromBuiltinHost": retired, "outdated": outdated_count }),
        )
        .await?;
    }
    Ok(())
}

/// What a pass found, for the state the pool is shown in.
#[derive(Clone, Copy, Debug, Default)]
struct PassOutcome {
    paused: bool,
    provisioning_paused: bool,
    host_blocked: bool,
    circuit_open: bool,
    failure_count: i64,
    /// This pass's start was deferred: no room on the host, or no VM slot.
    capacity_deferred: bool,
    /// The pool is pausing before its next start (see `Pool::retry_deferred`).
    retry_deferred: bool,
    /// The pool's last start, in an earlier pass, was deferred.
    wait_recorded: bool,
    /// This pass asked for no Tart runner because another Tart start runs.
    held_back: bool,
    outdated: usize,
    active: usize,
    /// How many of those stay only because GitHub does not confirm that they have no
    /// job (#452). It may never do so.
    unconfirmed: usize,
    desired: usize,
}

impl PassOutcome {
    /// What the pool row says; the pass fills in what it found.
    fn for_pool(pool: &Pool, now: i64) -> Self {
        Self {
            paused: pool.paused,
            circuit_open: pool.provision_circuit_open,
            failure_count: pool.provision_failure_count,
            retry_deferred: pool.retry_deferred(now),
            wait_recorded: pool.wait_recorded,
            ..Self::default()
        }
    }
}

/// The state a pool is shown in at the end of a pass.
///
/// A real block comes first: the pool is paused, provisioning is paused, or
/// the built-in host it depends on is off. Then a wait: the pool's latest
/// start was deferred, in this pass or (while it pauses before asking again)
/// in an earlier one. A wait is not a failure, so it is shown whatever the
/// pool's earlier failures, even with its circuit open (#102): the circuit
/// stays open, and the pool page says so, until a start succeeds or fails.
/// Only then do an open circuit (`blocked`) and a failure's pause (`backoff`).
fn pool_state(outcome: &PassOutcome) -> &'static str {
    // A pool held back behind another Tart start did not ask, so it keeps
    // the wait it had: still in the Mac's line, or not waiting.
    let waiting = outcome.capacity_deferred
        || (outcome.held_back && outcome.wait_recorded)
        || (outcome.retry_deferred && (outcome.failure_count == 0 || outcome.wait_recorded));
    if outcome.paused {
        "paused"
    } else if outcome.provisioning_paused {
        "provisioning-paused"
    } else if outcome.host_blocked {
        gridops_core::builtin_host::POOL_STATE
    } else if waiting {
        "waiting"
    } else if outcome.circuit_open {
        "blocked"
    } else if outcome.retry_deferred {
        "backoff"
    } else if outcome.outdated > 0 {
        "updating"
    } else if outcome.active.saturating_sub(outcome.unconfirmed) > outcome.desired {
        // Such a pool gets no machine, not even for a run, so only what goes by itself
        // counts.
        "draining"
    } else {
        "active"
    }
}

/// Stores the state the pass ended in; the wait reason is kept only while
/// the pool is waiting.
async fn finish_pool_pass(database: &SqlitePool, pool_id: &str, state: &str) -> Result<()> {
    sqlx::query("UPDATE runner_pools SET state=?,updated_at=? WHERE id=? AND state!='deleting'")
        .bind(state)
        .bind(now_millis())
        .bind(pool_id)
        .execute(database)
        .await?;
    if state != "waiting" {
        set_pool_wait_reason(database, pool_id, None).await?;
    }
    Ok(())
}

/// Raises the pool's desired count for the plain jobs it owns. `runners` are its
/// plain runners; those for one run are started besides (#409).
async fn maybe_scale_up(app: &Reconciler, pool: &Pool, runners: &[Runner]) -> Result<()> {
    if !pool.autoscaling_enabled || pool.paused {
        return Ok(());
    }
    let queued = plain_queued_jobs(&app.database, &pool.id).await?;
    if queued == 0 {
        return Ok(());
    }
    let busy = i64::try_from(
        runners
            .iter()
            .filter(|runner| runner.busy && active_status(&runner.status))
            .count(),
    )
    .unwrap_or(i64::MAX);
    let aggregate_target = scale_up_target(
        pool.desired_count,
        busy,
        queued,
        pool.queue_scale_factor,
        pool.max_count,
    );
    let repository_placement_needed = if pool.scope == "repository" {
        repository_capacities(&app.database, &pool.id)
            .await?
            .iter()
            .map(|capacity| repository_capacity_deficit(capacity, pool.queue_scale_factor).max(0))
            .sum::<i64>()
    } else {
        0
    };
    let providers = serde_json::from_str::<Vec<String>>(&pool.providers).unwrap_or_default();
    let labels = serde_json::from_str::<Vec<String>>(&pool.labels).unwrap_or_default();
    let provider_placement_needed =
        provider_capacities(&app.database, &pool.id, &providers, &labels)
            .await?
            .iter()
            .map(|capacity| provider_capacity_deficit(capacity, pool.queue_scale_factor).max(0))
            .sum::<i64>();
    let active = i64::try_from(
        runners
            .iter()
            .filter(|runner| active_status(&runner.status))
            .count(),
    )
    .unwrap_or(i64::MAX);
    let target = aggregate_target
        .max(active.saturating_add(repository_placement_needed))
        .max(active.saturating_add(provider_placement_needed))
        .min(pool.max_count);
    if target <= pool.desired_count {
        return Ok(());
    }
    let now = now_millis();
    sqlx::query("UPDATE runner_pools SET desired_count=?,state='scaling',updated_at=? WHERE id=? AND state!='deleting'")
        .bind(target)
        .bind(now)
        .bind(&pool.id)
        .execute(&app.database)
        .await?;
    system_event(
        app,
        Some(&pool.id),
        "info",
        "Autoscale requested",
        &format!(
            "{queued} queued jobs raised desired capacity from {} to {target}",
            pool.desired_count
        ),
        json!({ "queuedJobs": queued, "desiredCount": target }),
    )
    .await?;
    system_audit(
        app,
        "runner_pool.autoscaled",
        "runner_pool",
        &pool.id,
        json!({ "queuedJobs": queued, "desiredCount": target, "source": "polling" }),
    )
    .await?;
    Ok(())
}
async fn rebalance_repository_capacity(
    app: &Reconciler,
    view: &ManagerView,
    pool: &Pool,
    desired: i64,
) -> Result<i64> {
    if pool.paused {
        return Ok(0);
    }
    let current = runners(app, &pool.id).await?;
    let active = current
        .iter()
        .filter(|runner| !per_run::is_for_a_run(runner) && active_status(&runner.status))
        .count();
    if active < usize::try_from(desired).unwrap_or(usize::MAX) {
        return Ok(0);
    }
    evict_surplus_runner(app, view, pool, &current, None).await
}

/// How long a fleet runner must have listened for jobs, without one, before
/// queued fleet work may take its slot.
const FLEET_IDLE_EVICTION_GRACE_MS: i64 = 2 * 60 * 1_000;

/// How many runners a pass asks GitHub about, per pool, to find one whose place
/// it may take. The first in the order may all be connecting still.
const FLEET_EVICTION_LOOKUPS: usize = 8;

/// How soon GitHub is asked about the same runner again, whatever the answer was
/// or whether there was one. A runner that stays is asked about again at every
/// pass, up to eight per pool: at the default pace that is about a thousand
/// calls an hour per pool, against the installation's rate limit.
const FLEET_EVICTION_LOOKUP_GAP: Duration = Duration::from_secs(60);

/// How long those lookups may take together, so that a GitHub that does not
/// answer cannot hold up the pass.
const FLEET_EVICTION_LOOKUP_LIMIT: Duration = Duration::from_secs(10);

/// What GitHub's word lets waiting work have of a runner ([`gives_up_its_place`]).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum GivesUp {
    /// The runner keeps its place.
    Nothing,
    /// The place of a runner that listens for jobs.
    AWarmRunner,
    /// The place of one that is offline and takes no job any more.
    ADeadRunner,
}

/// What a pass may still ask GitHub about a pool's fleet runners, whoever wants
/// the place of one: fleet work that waits ([`evict_idle_fleet_runner`]) or a run
/// that waits in a full pool (`per_run::make_room`, #409).
struct Lookups {
    left: usize,
    time_left: Duration,
    /// What it may ask besides, about GitHub itself, once a question fails.
    doubt: unanswered::Doubt,
}

impl Lookups {
    fn new() -> Self {
        Self {
            left: FLEET_EVICTION_LOOKUPS,
            time_left: FLEET_EVICTION_LOOKUP_LIMIT,
            doubt: unanswered::Doubt::new(),
        }
    }

    /// Whether `runner`, running since `running_since`, may lose its place by
    /// GitHub's word ([`gives_up_its_place`]). Without an answer it keeps it, and
    /// how long that lasts is noted ([`unanswered`]). A
    /// runner asked about a moment ago is not asked about again, and does not
    /// use up the pass's share of questions.
    async fn give_up(
        &mut self,
        app: &Reconciler,
        pool: &Pool,
        runner: &Runner,
        running_since: i64,
    ) -> GivesUp {
        if self.left == 0
            || app
                .sightings
                .asked_within(&runner.id, FLEET_EVICTION_LOOKUP_GAP)
        {
            return GivesUp::Nothing;
        }
        self.left -= 1;
        app.sightings.asking(&runner.id);
        let asked = tokio::time::Instant::now();
        let worked = app.sightings.unanswered.works(runner.installation_id);
        let time = self.time_left;
        let answer = gives_up_its_place(app, pool, runner, running_since);
        let answer = tokio::time::timeout(time, answer).await;
        self.time_left = self.time_left.saturating_sub(asked.elapsed());
        match answer {
            Ok(Ok(gives_up)) => {
                unanswered::answered(app, pool, runner).await;
                gives_up
            }
            Ok(Err(error)) => {
                let failure = unanswered::Failure::Error(&error);
                unanswered::failed(app, pool, runner, failure, worked, &mut self.doubt).await;
                tracing::warn!(runner_id = %runner.id, error = ?error, "could not ask GitHub whether a fleet runner is idle; keeping it");
                GivesUp::Nothing
            }
            Err(_) => {
                let failure = unanswered::Failure::NoAnswerIn(time);
                unanswered::failed(app, pool, runner, failure, worked, &mut self.doubt).await;
                tracing::warn!(pool = %pool.id, runner_id = %runner.id, "GitHub did not say in time which fleet runners are idle; keeping them");
                self.left = 0;
                GivesUp::Nothing
            }
        }
    }

    /// Asks GitHub about those of `runners` that are on machines, only to note
    /// what it shows ([`sightings::Sightings::last_shown`]). They stay for queued
    /// jobs while a run waits (#409): unless one of them turns out to be offline,
    /// or another one listens, and then the next pass gives one up. The one asked
    /// about longest ago is first, so that each has its turn.
    async fn look_at(&mut self, app: &Reconciler, pool: &Pool, runners: &[String]) -> Result<()> {
        if self.left == 0 || runners.is_empty() {
            return Ok(());
        }
        let mut on_machines = self::runners(app, &pool.id).await?;
        on_machines.retain(|runner| runner.fleet && runners.contains(&runner.id));
        on_machines.sort_by_key(|runner| app.sightings.last_asked(&runner.id));
        for runner in &on_machines {
            self.give_up(app, pool, runner, now_millis()).await;
        }
        Ok(())
    }
}

/// Deletes one idle fleet runner while fleet work in the pool waits for host
/// capacity. Rebalancing leaves fleet runners alone, and the fleet scheduler
/// queues rather than reporting a full host, so without this idle runners hold
/// a machine indefinitely.
///
/// A GitHub runner that listens is only given up for a job that waits behind a
/// start request ([`wanted_place`]), and that it cannot take
/// itself: a job it could take keeps it (#405). A request with no job behind it is
/// the pool's own replacement of a runner that finished: giving up a warm runner
/// for it only gets a cold one of the same kind. One that is offline for good is
/// no warm runner, and goes for any request.
///
/// The database says which runners may be idle ([`idle_fleet_runners`]).
/// GitHub says whether one is ([`gives_up_its_place`]). Asking takes time, so the
/// database is asked again in the statement that claims the runner: a job that
/// arrived meanwhile keeps it, and of two passes or processes that chose the same
/// runner one removes it. The claim renews `updated_at`; for a runner that is kept
/// after all it is taken back ([`per_run::release`]), so that another can go. The
/// kept one must be seen listening anew before it is chosen again.
///
/// A runner of another CI platform (GitLab, Bitbucket) is only known to the
/// database, which is all that is asked, as it always was ([`idle_other_fleet_runner`]).
async fn evict_idle_fleet_runner(
    app: &Reconciler,
    view: &ManagerView,
    pool: &Pool,
    lookups: &mut Lookups,
    a_run_waits: bool,
) -> Result<bool> {
    let other = {
        let mut connection = app.database.acquire().await?;
        idle_other_fleet_runner(&mut connection, &pool.id, now_millis(), a_run_waits).await?
    };
    if let Some(idle) = other {
        let current = runners(app, &pool.id).await?;
        let Some(runner) = current.iter().find(|runner| runner.id == idle) else {
            return Ok(false);
        };
        tracing::info!(pool = %pool.id, runner = %runner.name, "evicting an idle fleet runner for queued work");
        return delete_runner(app, view, pool, runner).await;
    }
    let now = now_millis();
    let shown = app.sightings.last_shown();
    let (mut candidates, kept) = {
        let mut connection = app.database.acquire().await?;
        idle_fleet_runners(&mut connection, &pool.id, now, &shown, a_run_waits).await?
    };
    // Those asked about longest ago first, so that each has its turn: a warm
    // runner no job wants the place of stays, however often it is asked about.
    // Behind them those GitHub did not remove when they had been chosen (#452).
    candidates.sort_by_key(|(id, _)| {
        (
            app.sightings.removals.failed_at(id),
            app.sightings.last_asked(id),
        )
    });
    let current = if candidates.is_empty() {
        Vec::new()
    } else {
        runners(app, &pool.id).await?
    };
    let mut requests = JobsRequests::new();
    for (id, running_since) in &candidates {
        let Some(runner) = current.iter().find(|runner| runner.id == *id) else {
            continue;
        };
        // GitHub first: how long it has shown the runner listening counts from
        // the first time it is asked, and a job that comes later must not have
        // to wait for that.
        match lookups.give_up(app, pool, runner, *running_since).await {
            GivesUp::Nothing => continue,
            GivesUp::ADeadRunner => {}
            GivesUp::AWarmRunner => {
                match wanted_place(app, &pool.id, &runner.id, a_run_waits, &mut requests).await {
                    // Another pass may have given one up for it just now.
                    Ok(Some((machine, count)))
                        if app
                            .sightings
                            .given_up
                            .note(&runner.id, &pool.id, &machine, count) => {}
                    Ok(_) => continue,
                    Err(error) => {
                        tracing::warn!(runner_id = %runner.id, error = ?error, "could not read whether a job waits for an idle runner's place; keeping it");
                        continue;
                    }
                }
            }
        }
        let gone = match claim_idle_fleet_runner(app, pool, &runner.id, a_run_waits).await {
            Ok(per_run::Claim::Taken) => {
                app.sightings.forget(&runner.id);
                tracing::info!(pool = %pool.id, runner = %runner.name, "evicting an idle fleet runner for queued work");
                delete_runner(app, view, pool, runner).await
            }
            Ok(per_run::Claim::Needed) => {
                app.sightings.given_up.forget(&runner.id);
                continue;
            }
            Ok(per_run::Claim::Refused) => {
                app.sightings.given_up.forget(&runner.id);
                return Ok(false);
            }
            Err(error) => Err(error),
        };
        // It may have failed only once the runner was gone, and then its place comes.
        if !matches!(gone, Ok(true)) && in_service(app, &runner.id).await.unwrap_or(true) {
            app.sightings.given_up.forget(&runner.id);
        }
        if matches!(gone, Ok(false)) {
            per_run::release(app, runner).await?;
        }
        return gone;
    }
    lookups.look_at(app, pool, &kept).await?;
    Ok(false)
}

/// Whether the runner has not been removed.
async fn in_service(app: &Reconciler, runner: &str) -> Result<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM runners WHERE id=? AND deleted_at IS NULL)",
    )
    .bind(runner)
    .fetch_one(&app.database)
    .await?)
}

/// Claims `runner` for its removal ([`CLAIM_IDLE_FLEET_RUNNER`]), if it can.
/// While a run waits, whether a queued job needs the runner is read under the
/// same write lock, so that two passes never give up the last one a job needs.
async fn claim_idle_fleet_runner(
    app: &Reconciler,
    pool: &Pool,
    runner: &str,
    a_run_waits: bool,
) -> Result<per_run::Claim> {
    let shown = app.sightings.last_shown();
    let mut transaction = app.database.begin_with("BEGIN IMMEDIATE").await?;
    let claim =
        claim_for_waiting_work(&mut transaction, &pool.id, runner, &shown, a_run_waits).await?;
    transaction.commit().await?;
    Ok(claim)
}

/// The part of [`claim_idle_fleet_runner`] under the write lock, for which every
/// webhook waits.
async fn claim_for_waiting_work(
    connection: &mut SqliteConnection,
    pool_id: &str,
    runner: &str,
    shown: &LastShown,
    a_run_waits: bool,
) -> Result<per_run::Claim> {
    let now = now_millis();
    let grace = now - FLEET_IDLE_EVICTION_GRACE_MS;
    let (arch, cutoff, heartbeat_now) = label_binds();
    let a_run_start_waits = a_run_start_waits(connection, pool_id).await?;
    let a_run_waits = a_run_waits || a_run_start_waits;
    if a_run_waits {
        // Another process has given one up and still asks GitHub to remove it.
        // Once its row has left service the statement below sees that it goes.
        if per_run::another_runner_is_claimed(connection, pool_id, runner, grace).await? {
            return Ok(per_run::Claim::Refused);
        }
        if a_run_start_waits && jobs_need_runner(connection, pool_id, runner, grace, shown).await? {
            return Ok(per_run::Claim::Needed);
        }
    }
    let served = requests_with_a_place_coming(connection, pool_id, a_run_waits, "[]").await?;
    let claimed = sqlx::query(CLAIM_IDLE_FLEET_RUNNER)
        .bind(now)
        .bind(runner)
        .bind(grace)
        .bind(grace)
        .bind(&served)
        .bind(cutoff)
        .bind(heartbeat_now)
        .bind(arch)
        .bind(cutoff)
        .bind(heartbeat_now)
        .bind(&served)
        .bind(cutoff)
        .bind(heartbeat_now)
        // None is needed: the runner, the only one this is about, is not.
        .bind("[]")
        .execute(connection)
        .await?
        .rows_affected()
        == 1;
    Ok(if claimed {
        per_run::Claim::Taken
    } else {
        per_run::Claim::Refused
    })
}

/// Whether a start request of the pool for a run's runner waits for a machine.
async fn a_run_start_waits(connection: &mut SqliteConnection, pool_id: &str) -> Result<bool> {
    Ok(sqlx::query(gridops_core::per_run::QUEUED_RUN_STARTS)
        .bind(pool_id)
        .fetch_optional(connection)
        .await?
        .is_some())
}

/// The queued start requests that a machine could take, by machine. Read once per
/// eviction of a pool.
type JobsRequests = std::collections::HashMap<String, Vec<given_up::Waiting>>;

/// The machine of the idle runner `runner_id` of `pool_id`, if a job waits there that
/// would be served on its place: one behind a start request of any pool that the
/// machine could take. With it comes the count for [`given_up::GivenUpRunners::note`].
/// That the runner cannot take the job itself is known already: else it would be none
/// of [`idle_fleet_runners`]. A request that waits because its own pool is full is
/// helped only by a runner of that pool. One that gets the room of a runner given up
/// already needs no other ([`given_up`], #437), nor does one of this pool whose place
/// is on its way back while a run waits ([`requests_with_a_place_coming`]).
async fn wanted_place(
    app: &Reconciler,
    pool_id: &str,
    runner_id: &str,
    a_run_waits: bool,
    requests: &mut JobsRequests,
) -> Result<Option<(String, u64)>> {
    let Some(machine) = warm_runner::machine_of(&app.database, runner_id).await? else {
        return Ok(None);
    };
    let on_it = waiting_on(app, &machine, requests).await?.to_vec();
    if !on_it.iter().any(|it| it.for_a_job) {
        return Ok(None);
    }
    // Once, and before all that is read below.
    let given_up = app.sightings.given_up.snapshot();
    let mut unserved: HashSet<String> = if given_up.is_empty() {
        on_it
            .iter()
            .filter(|it| it.for_a_job)
            .map(|it| it.request.id.clone())
            .collect()
    } else {
        let mut machines = vec![(machine.clone(), on_it.clone())];
        for other in given_up.machines() {
            if other != machine {
                let on_other = waiting_on(app, &other, requests).await?.to_vec();
                machines.push((other, on_other));
            }
        }
        // By name, so that the answer is the same whichever runner is asked about.
        machines.sort_by(|(a, _), (b, _)| a.cmp(b));
        // The room and who waits for it as of one moment: a request that a machine took
        // since `requests` was read is in the one no more, nor its room in the other.
        let mut read = app.database.begin().await?;
        let coming = given_up::Coming::load(&given_up, &mut read).await?;
        let order = warm_runner::admission_order(&mut read).await?;
        drop(read);
        coming.without_a_place(&order, &machines)
    };
    unserved.retain(|id| {
        on_it.iter().any(|it| {
            it.request.id == *id
                && (it.request.pool_id == pool_id || !it.request.waits_for_its_pool())
        })
    });
    if unserved.is_empty() {
        return Ok(None);
    }
    let on_their_way: Vec<String> = {
        let mut connection = app.database.acquire().await?;
        let a_run_waits = a_run_waits || a_run_start_waits(&mut connection, pool_id).await?;
        // The places of those noted are counted above, for whoever gets them: that may be
        // an older job of another pool, and not the run.
        let noted = given_up.runners()?;
        serde_json::from_str(
            &requests_with_a_place_coming(&mut connection, pool_id, a_run_waits, &noted).await?,
        )?
    };
    unserved.retain(|request| !on_their_way.contains(request));
    // A machine may have taken it since the requests were read, while GitHub was asked.
    let still_waits: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM json_each(?) asked
                          JOIN workload_intents request ON request.id=asked.value
                         WHERE request.status='queued')",
    )
    .bind(serde_json::to_string(&unserved)?)
    .fetch_one(&app.database)
    .await?;
    Ok(still_waits.then_some((machine, given_up.count())))
}

/// The start requests that `machine` could take, and whether a job waits behind each.
/// Each pool's demand is read once per pass of the reconciler ([`demands::PassDemands`]).
async fn waiting_on<'a>(
    app: &Reconciler,
    machine: &str,
    requests: &'a mut JobsRequests,
) -> Result<&'a [given_up::Waiting]> {
    if !requests.contains_key(machine) {
        let queued = warm_runner::queued_requests_on(&app.database, machine).await?;
        let mut asked = HashSet::new();
        let mut with_a_job = HashSet::new();
        for request in &queued {
            if !asked.insert(&request.pool_id) {
                continue;
            }
            let demand = app
                .demands
                .of(
                    &app.database,
                    &request.pool_id,
                    request.queue_scale_factor,
                    &app.sightings.last_shown(),
                )
                .await?;
            with_a_job.extend(
                demand
                    .queued_starts
                    .iter()
                    .filter(|start| start.for_a_job)
                    .map(|start| start.runner.clone()),
            );
        }
        requests.insert(machine.to_owned(), given_up::waiting(queued, &with_a_job));
    }
    Ok(&requests[machine])
}

/// Whether GitHub's word lets waiting work take the place of `runner`, running
/// since `running_since`:
///
/// - it has been online without a job for the whole grace period, as far as
///   passes have seen. What it needed to connect does not count;
/// - or it is offline, and it is not connecting any more: it was seen online
///   and has been offline for the registration limit, or it was never seen
///   online, has run for the registration limit and has been seen offline for
///   the grace period (a first sighting after a restart of the reconciler, which
///   has forgotten what it saw, is not enough). GitHub not knowing the runner
///   (404) counts as offline.
///
/// A runner without a GitHub id, as a persistent one is before its first job, is
/// looked up by name. Any other answer keeps the runner, and so does none.
async fn gives_up_its_place(
    app: &Reconciler,
    pool: &Pool,
    runner: &Runner,
    running_since: i64,
) -> Result<GivesUp> {
    use sightings::Shown;

    let token = installation_token(app, runner.installation_id)
        .await
        .context(unanswered::NoToken)?
        .context(unanswered::NoToken)?;
    let target = registration_target(pool, runner);
    let answer = match runner.github_runner_id {
        Some(id) => app.github.runner(target, &token, id).await?,
        None => {
            app.github
                .runner_by_name(target, &token, &runner.name)
                .await?
        }
    };
    let shown = match answer
        .as_ref()
        .map(|answer| (answer.status.as_str(), answer.busy))
    {
        Some((_, true)) => Shown::Busy,
        Some(("online", false)) => Shown::Listening,
        Some(("offline", false)) | None => Shown::Offline,
        Some((status, false)) => bail!("GitHub shows the runner as {status:?}"),
    };
    let noted = app.sightings.note(&runner.id, shown);
    let gives_up = match shown {
        Shown::Busy => false,
        Shown::Listening => noted.for_millis >= FLEET_IDLE_EVICTION_GRACE_MS,
        Shown::Offline if noted.connected => noted.for_millis >= fleet::REGISTRATION_TIMEOUT_MILLIS,
        Shown::Offline => {
            now_millis() - running_since >= fleet::REGISTRATION_TIMEOUT_MILLIS
                && noted.for_millis >= FLEET_IDLE_EVICTION_GRACE_MS
        }
    };
    Ok(match shown {
        _ if !gives_up => GivesUp::Nothing,
        Shown::Offline => GivesUp::ADeadRunner,
        Shown::Listening | Shown::Busy => GivesUp::AWarmRunner,
    })
}

/// The binds of [`gridops_core::pool_runs_job_on_runners_system!`]: the
/// architecture label, then the heartbeat cutoff and now.
fn label_binds() -> (&'static str, i64, i64) {
    let (cutoff, now) = gridops_core::platform_eligibility();
    (gridops_core::runner_arch_label(), cutoff, now)
}

/// The fleet runners of `pool_id` that may be idle, as far as the database
/// knows, while fleet work in the pool waits: longest unchanged first, each with
/// when it was first seen running. And the runners that stay for a queued job that
/// is no longer new while a run's start request waits, which are not among them;
/// none otherwise, since every runner that could take a queued job stays then
/// (`fleet_runner_may_be_idle!`).
///
/// What jobs wait is read once for all runners ([`runners_jobs_need`]), and not at
/// all while no start request does.
async fn idle_fleet_runners(
    connection: &mut SqliteConnection,
    pool_id: &str,
    now: i64,
    shown: &LastShown,
    a_run_waits: bool,
) -> Result<(Vec<(String, i64)>, Vec<String>)> {
    let a_start_waits =
        sqlx::query("SELECT 1 FROM workload_intents WHERE status='queued' AND pool_id=? LIMIT 1")
            .bind(pool_id)
            .fetch_optional(&mut *connection)
            .await?
            .is_some();
    if !a_start_waits {
        return Ok((Vec::new(), Vec::new()));
    }
    let grace = now - FLEET_IDLE_EVICTION_GRACE_MS;
    let (cutoff, heartbeat_now) = gridops_core::platform_eligibility();
    let needed = runners_jobs_need(connection, pool_id, grace, shown).await?;
    let a_run_start_waits = a_run_start_waits(connection, pool_id).await?;
    let a_run_waits = a_run_waits || a_run_start_waits;
    let served = requests_with_a_place_coming(connection, pool_id, a_run_waits, "[]").await?;
    let candidates = sqlx::query_as(IDLE_FLEET_RUNNERS)
        .bind(pool_id)
        .bind(grace)
        .bind(grace)
        .bind(&served)
        .bind(cutoff)
        .bind(heartbeat_now)
        .bind(serde_json::to_string(&needed.could_take_a_job)?)
        .bind(&served)
        .bind(cutoff)
        .bind(heartbeat_now)
        .bind(serde_json::to_string(&needed.iter().collect::<Vec<_>>())?)
        .fetch_all(&mut *connection)
        .await?;
    let kept = if a_run_start_waits {
        needed.by_older_jobs.into_iter().collect()
    } else {
        Vec::new()
    };
    Ok((candidates, kept))
}

/// The first of [`idle_fleet_runners`].
#[cfg(test)]
async fn idle_fleet_runner_to_evict(
    database: &SqlitePool,
    pool_id: &str,
    now: i64,
) -> Result<Option<String>> {
    let mut connection = database.acquire().await?;
    Ok(
        idle_fleet_runners(&mut connection, pool_id, now, &LastShown::default(), false)
            .await?
            .0
            .into_iter()
            .next()
            .map(|(id, _)| id),
    )
}

/// The idle fleet runner of `pool_id` of another CI platform than GitHub that
/// [`evict_idle_fleet_runner`] gives up for queued work, as it always did:
/// idle for the grace period, with start requests of its pool waiting and no
/// queued job for its OS in its repository. GitLab and Bitbucket have nothing
/// like the GitHub runner list to ask whether a runner is busy, and a GitLab
/// runner serves only its own connection, so what the database says stands.
async fn idle_other_fleet_runner(
    connection: &mut SqliteConnection,
    pool_id: &str,
    now: i64,
    a_run_waits: bool,
) -> Result<Option<String>> {
    let (cutoff, heartbeat_now) = gridops_core::platform_eligibility();
    let a_run_waits = a_run_waits || a_run_start_waits(connection, pool_id).await?;
    let served = requests_with_a_place_coming(connection, pool_id, a_run_waits, "[]").await?;
    Ok(sqlx::query_scalar(IDLE_OTHER_FLEET_RUNNER)
        .bind(pool_id)
        .bind(now - FLEET_IDLE_EVICTION_GRACE_MS)
        .bind(served)
        .bind(cutoff)
        .bind(heartbeat_now)
        .fetch_optional(connection)
        .await?)
}

/// The start requests of a pool that wait for a place that is on its way back: in
/// a full pool any place of it, else room on a machine that could take the
/// request. Another runner of the pool has left there, and its machine has still
/// to prove it gone. Binds the pool, whether the pool is full and a place of it is
/// coming back, and the heartbeat cutoff and now of
/// [`fleet_authorized_backends!`](gridops_core::fleet_authorized_backends), then as `?5`
/// the runners whose places don't count, a JSON array.
const REQUESTS_WITH_A_PLACE_COMING: &str = concat!(
    "SELECT waiting.id FROM workload_intents waiting
      WHERE waiting.pool_id=? AND waiting.status='queued' AND (? OR EXISTS (",
    gridops_core::fleet_authorized_backends!("waiting.profile_id"),
    " AND ",
    gridops_core::fleet_profile_selects_host!("p", "b"),
    " AND ",
    gridops_core::unsettled_without_row!(
        "waiting.pool_id",
        concat!(
            "left_over.host_id=b.host_id
             AND left_over.workload_id NOT IN (SELECT value FROM json_each(?5)) AND NOT ",
            gridops_core::not_coming_back!()
        )
    ),
    ">0))"
);

/// How many places of pool `?1` are on their way back, as
/// [`PoolPlaces::coming_back`](gridops_core::PoolPlaces) counts them. Asked first:
/// it reads no runner in service, and most of the time there is none. Without those of
/// the runners `?2`, a JSON array.
const PLACES_COMING_BACK: &str = concat!(
    "SELECT ",
    gridops_core::unsettled_without_row!(
        "?1",
        concat!(
            "left_over.workload_id NOT IN (SELECT value FROM json_each(?2)) AND NOT ",
            gridops_core::not_coming_back!()
        )
    )
);

/// Those requests, as a JSON array, for which no idle runner is given up now: one
/// place costs one runner, for a plain request as for a run's (#409). Only while
/// a run waits for the pool. Otherwise there are none here; what the runners given up
/// for a job leave behind counts always ([`given_up`], #437). The places of the runners
/// `except`, a JSON array, don't count: who gets those is known already.
async fn requests_with_a_place_coming(
    connection: &mut SqliteConnection,
    pool_id: &str,
    a_run_waits: bool,
    except: &str,
) -> Result<String> {
    if !a_run_waits {
        return Ok("[]".to_owned());
    }
    let coming_back: i64 = sqlx::query_scalar(PLACES_COMING_BACK)
        .bind(pool_id)
        .bind(except)
        .fetch_one(&mut *connection)
        .await?;
    if coming_back == 0 {
        return Ok("[]".to_owned());
    }
    // As admission counts, for a plain runner too.
    let places = gridops_core::pool_places(&mut *connection, pool_id).await?;
    let (cutoff, now) = gridops_core::platform_eligibility();
    let requests: Vec<String> = sqlx::query_scalar(REQUESTS_WITH_A_PLACE_COMING)
        .bind(pool_id)
        .bind(places.for_a_run <= 0)
        .bind(cutoff)
        .bind(now)
        .bind(except)
        .fetch_all(connection)
        .await?;
    Ok(serde_json::to_string(&requests)?)
}

/// SQL: a start request of the pool of fleet runner `r` waits for a machine, and
/// `r` may cost its place for it. A request for a run's runner costs only a
/// runner whose machine could take it, and none while another runner of the pool
/// is leaving that machine: its room is on its way back (#409). With `a_run`,
/// only such a request counts. Binds the requests that don't count, as a JSON
/// array ([`requests_with_a_place_coming`]), then the heartbeat cutoff and now of
/// [`fleet_authorized_backends!`](gridops_core::fleet_authorized_backends).
macro_rules! fleet_work_waits {
    () => {
        fleet_work_waits!(@request "NOT", "OR")
    };
    (a_run) => {
        fleet_work_waits!(@request "", "AND")
    };
    (@request $is_for_a_run:literal, $and_or_or:literal) => {
        concat!(
            r#"EXISTS (SELECT 1 FROM workload_intents waiting
                         WHERE waiting.pool_id=r.pool_id AND waiting.status='queued'
                           AND waiting.id NOT IN (SELECT value FROM json_each(?))
                           AND ("#,
            $is_for_a_run,
            r#" EXISTS (SELECT 1 FROM runners asking
                                             WHERE asking.id=waiting.workload_id AND asking.target_run_id IS NOT NULL) "#,
            $and_or_or,
            " EXISTS (",
            gridops_core::fleet_authorized_backends!("waiting.profile_id"),
            " AND ",
            gridops_core::fleet_profile_selects_host!("p", "b"),
            " AND b.host_id IN (SELECT placed.host_id FROM workload_placements placed WHERE placed.workload_id=r.id) AND ",
            gridops_core::unsettled_without_row!(
                "r.pool_id",
                concat!(
                    "left_over.host_id=b.host_id AND NOT ",
                    gridops_core::not_coming_back!()
                )
            ),
            "=0)))"
        )
    };
}

/// [`idle_other_fleet_runner`]. Binds the pool, the end of the grace period, and
/// the three of `fleet_work_waits!`. A runner for one run is GitHub's, so it is
/// never one of these; a job that only such a runner can take keeps none (#409).
const IDLE_OTHER_FLEET_RUNNER: &str = concat!(
    r#"SELECT r.id FROM runners r
          WHERE r.pool_id=? AND r.status IN ('online','idle') AND r.busy=0 AND r.updated_at<?
            AND r.ci_platform<>'github'
            AND EXISTS (SELECT 1 FROM workload_intents own WHERE own.workload_id=r.id)
            AND "#,
    fleet_work_waits!(),
    r#"
            AND NOT EXISTS (SELECT 1 FROM workflow_jobs job JOIN workflow_runs run ON run.id=job.run_id
                             WHERE run.repository_id=r.target_repository_id AND job.status IN ('queued','waiting')
                               AND run.status!='completed'
                               AND (instr(lower(job.labels),'"'||lower(r.os)||'"')>0
                                    OR (instr(lower(job.labels),'"linux"')=0 AND instr(lower(job.labels),'"windows"')=0
                                        AND instr(lower(job.labels),'"macos"')=0))
                               AND NOT EXISTS (SELECT 1 FROM json_each(job.labels) asked WHERE "#,
    gridops_core::own_run_label!("job", "CAST(asked.value AS TEXT)"),
    r#"))
          ORDER BY r.updated_at LIMIT 1"#
);

/// SQL: fleet runner `r` may be idle, and fleet work of its pool waits. Binds the
/// end of the grace period twice, then the three of `fleet_work_waits!` (the
/// requests that don't count, the heartbeat cutoff and now), then those of
/// [`gridops_core::queued_jobs_runner_could_take!`] ([`label_binds`]), then the
/// three of `fleet_work_waits!` again and the runners queued jobs need, as a JSON
/// array ([`runners_jobs_need`]). None is
/// numbered: `sqlx` gives the anonymous binds of a statement that also has
/// numbered ones its first values again, not the ones after the numbered.
///
/// - It is registered for no run: such a runner has its own clean-up (#409).
/// - It is idle for certain, as far as jobs that name a runner tell.
/// - Its status has not changed in the grace period: it may just have finished
///   a job.
/// - No job waits that it could take
///   ([`gridops_core::queued_jobs_runner_could_take!`]): GitHub may have given it
///   that job already, and show it as queued still. Or a run's request waits that
///   its machine could take, and no queued job needs this runner
///   ([`runners_jobs_need`]): a run doesn't wait for as long as a job does that
///   nobody takes (#409).
///
/// With `one_of_many` for a statement about many runners: it reads the open jobs
/// once, and binds the runners that could take a queued job, as a JSON array
/// ([`NeededRunners::could_take_a_job`](gridops_core::idle_runner::NeededRunners)),
/// in place of the three binds of `queued_jobs_runner_could_take!`.
macro_rules! fleet_runner_may_be_idle {
    () => {
        fleet_runner_may_be_idle!(
            @when gridops_core::runner_is_settled_idle!("r", "?"),
            concat!(
                "EXISTS (SELECT 1 FROM ",
                gridops_core::queued_jobs_runner_could_take!(),
                ")"
            )
        )
    };
    (one_of_many) => {
        fleet_runner_may_be_idle!(
            @when gridops_core::runner_is_settled_idle!(one_of_many "r", "?"),
            "r.id IN (SELECT value FROM json_each(?))"
        )
    };
    (@when $settled:expr, $could_take_a_job:expr) => {
        concat!(
            $settled,
            " AND r.updated_at<=? AND r.ci_platform='github' AND r.target_run_id IS NULL
            AND EXISTS (SELECT 1 FROM workload_intents own WHERE own.workload_id=r.id)
            AND ((",
            fleet_work_waits!(),
            " AND NOT ",
            $could_take_a_job,
            ") OR (",
            fleet_work_waits!(a_run),
            " AND r.id NOT IN (SELECT value FROM json_each(?))))"
        )
    };
}

/// [`idle_fleet_runners`]. Binds the pool, the end of the grace period twice, the
/// three of `fleet_work_waits!`, the runners that could take a queued job, those
/// three again, and the runners queued jobs need (`fleet_runner_may_be_idle!`).
const IDLE_FLEET_RUNNERS: &str = concat!(
    "SELECT r.id,COALESCE(r.registered_at,r.updated_at) FROM runners r WHERE r.pool_id=? AND ",
    fleet_runner_may_be_idle!(one_of_many),
    " ORDER BY r.updated_at,r.id"
);

/// Claims a runner for its removal, if it still may be idle. Binds now and the
/// runner, then those of `fleet_runner_may_be_idle!`.
const CLAIM_IDLE_FLEET_RUNNER: &str = concat!(
    "UPDATE runners AS r SET updated_at=? WHERE r.id=? AND ",
    fleet_runner_may_be_idle!()
);

/// Deletes one idle runner that has no work, when a repository or provider is
/// short of runners, so the freed slot can be provisioned where it is needed.
/// With `provider`, only that provider's runners are considered.
async fn evict_surplus_runner(
    app: &Reconciler,
    view: &ManagerView,
    pool: &Pool,
    current: &[Runner],
    provider: Option<&str>,
) -> Result<i64> {
    let capacities = if pool.scope == "repository" {
        repository_capacities(&app.database, &pool.id).await?
    } else {
        Vec::new()
    };
    let providers = serde_json::from_str::<Vec<String>>(&pool.providers).unwrap_or_default();
    let labels = serde_json::from_str::<Vec<String>>(&pool.labels).unwrap_or_default();
    let provider_capacities =
        provider_capacities(&app.database, &pool.id, &providers, &labels).await?;
    // Fleet runners are placed by the fleet scheduler; the provider and
    // repository counts here don't describe them. A runner out of sight may
    // not be removed, so it is not a candidate either.
    let current = current
        .iter()
        .filter(|runner| {
            !runner.fleet && !per_run::is_for_a_run(runner) && !view.out_of_sight(runner)
        })
        .cloned()
        .collect::<Vec<_>>();
    // Nor is one that is still connecting or has a job (#405).
    let ids = current
        .iter()
        .map(|runner| runner.id.clone())
        .collect::<Vec<_>>();
    let settled: Vec<String> = sqlx::query_scalar(SETTLED_RUNNERS)
        .bind(serde_json::to_string(&ids)?)
        .bind(now_millis() - FLEET_IDLE_EVICTION_GRACE_MS)
        .fetch_all(&app.database)
        .await?;
    let mut current = current
        .into_iter()
        .filter(|runner| settled.contains(&runner.id))
        .collect::<Vec<_>>();
    current.sort_by_key(|runner| app.sightings.removals.failed_at(&runner.id));
    let Some(runner) = surplus_runner(
        &current,
        &capacities,
        &provider_capacities,
        &providers,
        pool.queue_scale_factor,
        provider,
    ) else {
        return Ok(0);
    };
    Ok(i64::from(delete_runner(app, view, pool, runner).await?))
}

fn surplus_runner<'a>(
    runners: &'a [Runner],
    capacities: &[RepositoryCapacity],
    provider_capacities: &[ProviderCapacity],
    providers: &[String],
    factor: i64,
    provider: Option<&str>,
) -> Option<&'a Runner> {
    let repository_needs_capacity = capacities
        .iter()
        .any(|capacity| repository_capacity_deficit(capacity, factor) > 0);
    let provider_needs_capacity = provider_capacities
        .iter()
        .any(|capacity| provider_capacity_deficit(capacity, factor) > 0);
    if !repository_needs_capacity && !provider_needs_capacity {
        return None;
    }
    let surplus = capacities
        .iter()
        .filter(|capacity| {
            capacity.active
                > capacity
                    .busy
                    .saturating_add(capacity.queued.saturating_mul(factor))
        })
        .map(|capacity| capacity.repository_id)
        .collect::<HashSet<_>>();
    let provider_surplus = provider_capacities
        .iter()
        .filter(|capacity| {
            capacity.active
                > capacity
                    .busy
                    .saturating_add(capacity.queued.saturating_mul(factor))
        })
        .map(|capacity| capacity.provider.as_str())
        .collect::<HashSet<_>>();
    let membership = capacities
        .iter()
        .map(|capacity| capacity.repository_id)
        .collect::<HashSet<_>>();
    runners.iter().find(|runner| {
        runner.ci_platform != "bitbucket"
            && !runner.busy
            && active_status(&runner.status)
            && provider.is_none_or(|provider| runner.provider == provider)
            && (provider_surplus.contains(runner.provider.as_str())
                || !providers.contains(&runner.provider)
                || runner.target_repository_id.is_some_and(|repository_id| {
                    surplus.contains(&repository_id) || !membership.contains(&repository_id)
                }))
    })
}

/// Lowers the pool's desired count once its plain `runners` are idle and no
/// plain job waits; runners for one run have their own clean-up (#409).
async fn maybe_scale_down(app: &Reconciler, pool: &Pool, runners: &[Runner]) -> Result<()> {
    if !pool.autoscaling_enabled || pool.paused || pool.desired_count <= pool.min_count {
        return Ok(());
    }
    // Bitbucket does not publish a per-step busy signal to GridOps. Keep its
    // persistent runner until an operator explicitly removes or pauses it.
    if runners
        .iter()
        .any(|runner| runner.ci_platform == "bitbucket")
    {
        return Ok(());
    }
    // Any other pool scales down only when it is wholly idle and owns nothing
    // queued. A "Choose last" pool (#310) skips those two guards: GitHub hands
    // a job to any idle runner with matching labels, so idle runners kept
    // online here would take work a "Choose first" pool should get.
    if !pool.choose_last {
        if runners.iter().any(|runner| runner.busy) {
            return Ok(());
        }
        if plain_queued_jobs(&app.database, &pool.id).await? > 0 {
            return Ok(());
        }
    }
    let last_activity = runners
        .iter()
        .map(|runner| runner.updated_at)
        .max()
        .unwrap_or(0);
    if !idle_period_elapsed(now_millis(), pool.idle_timeout_minutes, last_activity) {
        return Ok(());
    }
    let target = if pool.choose_last {
        // Its own demand, sized as scale-up sizes it: the busy runners plus
        // the queued jobs it owns. Tiered ownership gives it a job only when
        // every higher-tier pool that could run it has no room, so this is
        // the overflow it really has.
        let busy = i64::try_from(
            runners
                .iter()
                .filter(|runner| runner.busy && active_status(&runner.status))
                .count(),
        )
        .unwrap_or(i64::MAX);
        let queued = plain_queued_jobs(&app.database, &pool.id).await?;
        scale_up_target(
            pool.min_count,
            busy,
            queued,
            pool.queue_scale_factor,
            pool.max_count,
        )
    } else {
        pool.min_count
    };
    if target >= pool.desired_count {
        return Ok(());
    }
    sqlx::query("UPDATE runner_pools SET desired_count=?,state='scaling',updated_at=? WHERE id=? AND state!='deleting'")
        .bind(target)
        .bind(now_millis())
        .bind(&pool.id)
        .execute(&app.database)
        .await?;
    system_audit(
        app,
        "runner_pool.autoscaled_down",
        "runner_pool",
        &pool.id,
        json!({ "desiredCount": target }),
    )
    .await?;
    Ok(())
}

async fn retry_github_runner_cleanup(app: &Reconciler) -> Result<()> {
    let now = now_millis();
    let pending = sqlx::query_as::<_, PendingGitHubCleanup>(
        r#"SELECT id,installation_id,target_owner,target_repository,github_runner_id,
          runner_name,attempts,updated_at FROM github_runner_cleanup
          WHERE next_attempt_at<=? ORDER BY next_attempt_at LIMIT 25"#,
    )
    .bind(now)
    .fetch_all(&app.database)
    .await?;
    let began = tokio::time::Instant::now();
    for cleanup in pending {
        // The rest has its turn in the next pass: GitHub may hang on each (#452).
        if began.elapsed() >= removals::ONE_REMOVAL {
            break;
        }
        let result = async {
            let registration = UnwantedRegistration {
                runner_id: &cleanup.id,
                runner_name: &cleanup.runner_name,
                installation_id: cleanup.installation_id,
                owner: &cleanup.target_owner,
                repository: cleanup.target_repository.as_deref(),
                github_runner_id: cleanup.github_runner_id,
            };
            if cleanup.github_runner_id.is_some() {
                return remove_from_github(app, &registration).await.map(drop);
            }
            // The container first, as in `undo_start`. If it stays and there is no
            // registration, the runner may register yet: that is not the end of it.
            let container = remove_leftover_container(app, &cleanup.id).await;
            let removed = remove_from_github(app, &registration).await?;
            if let Err(error) = container {
                if removed.is_none() {
                    return Err(error.context("the runner's container may still register it"));
                }
                tracing::warn!(runner_id = %cleanup.id, error = ?error, "could not remove the container of a deleted runner; it is removed once it has exited");
            }
            Result::<()>::Ok(())
        }
        .await;
        match result {
            Ok(()) => {
                // Renewed since it was read, it asks for another look: the runner may
                // have registered itself after this one (#480).
                let done =
                    sqlx::query("DELETE FROM github_runner_cleanup WHERE id=? AND updated_at=?")
                        .bind(&cleanup.id)
                        .bind(cleanup.updated_at)
                        .execute(&app.database)
                        .await?;
                if done.rows_affected() == 0 {
                    continue;
                }
                system_audit(
                    app,
                    "runner.github_cleanup_completed",
                    "runner",
                    &cleanup.id,
                    json!({ "attempts": cleanup.attempts + 1 }),
                )
                .await?;
            }
            Err(error) => {
                let message = format!("{error:#}").chars().take(2_000).collect::<String>();
                let attempts = cleanup.attempts.saturating_add(1);
                let next_attempt_at = now.saturating_add(github_cleanup_backoff_ms(attempts));
                sqlx::query(
                    "UPDATE github_runner_cleanup SET attempts=?,last_error=?,next_attempt_at=?,updated_at=? WHERE id=?",
                )
                .bind(attempts)
                .bind(&message)
                .bind(next_attempt_at)
                .bind(now)
                .bind(&cleanup.id)
                .execute(&app.database)
                .await?;
                tracing::warn!(runner_id = %cleanup.id, attempts, error = %message, "GitHub runner cleanup remains deferred");
            }
        }
    }
    Ok(())
}

fn github_cleanup_backoff_ms(attempts: i64) -> i64 {
    let exponent = u32::try_from(attempts.saturating_sub(1).clamp(0, 7)).unwrap_or(7);
    30_000_i64.saturating_mul(1_i64 << exponent).min(3_600_000)
}

async fn record_capacity_sample(app: &Reconciler, pool: &Pool, runners: &[Runner]) -> Result<()> {
    let online = runners
        .iter()
        .filter(|runner| matches!(runner.status.as_str(), "online" | "idle" | "busy"))
        .count();
    let busy = runners.iter().filter(|runner| runner.busy).count();
    let available = online.saturating_sub(busy);
    let queued = assigned_queued_jobs(&app.database, &pool.id).await?;
    let recorded_at = now_millis().div_euclid(60_000) * 60_000;
    sqlx::query(
        r#"INSERT INTO capacity_samples (id,installation_id,pool_id,available,busy,queued,recorded_at)
          VALUES (?,?,?,?,?,?,?) ON CONFLICT(pool_id,recorded_at) DO UPDATE SET
          available=excluded.available,busy=excluded.busy,queued=excluded.queued"#,
    )
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(pool.installation_id)
    .bind(&pool.id)
    .bind(i64::try_from(available).unwrap_or(i64::MAX))
    .bind(i64::try_from(busy).unwrap_or(i64::MAX))
    .bind(queued)
    .bind(recorded_at)
    .execute(&app.database)
    .await?;
    Ok(())
}

async fn maybe_sync_github(app: &Reconciler) -> Result<()> {
    let now = now_millis();
    let interval_seconds = setting_i64(&app.database, "githubSyncIntervalSeconds", 60)
        .await
        .clamp(30, 3_600);
    let last_sync = setting_i64(&app.database, "lastGithubSyncAt", 0).await;
    if now.saturating_sub(last_sync) < interval_seconds * 1_000 {
        return Ok(());
    }
    sqlx::query(
        r#"INSERT INTO settings (key,value,updated_at) VALUES ('lastGithubSyncAt',?,?)
           ON CONFLICT(key) DO UPDATE SET value=excluded.value,updated_at=excluded.updated_at"#,
    )
    .bind(now.to_string())
    .bind(now)
    .execute(&app.database)
    .await?;
    if let Err(error) = sync_organization_pool_repositories(app).await {
        tracing::warn!(error = ?error, "organization repository discovery failed");
    }
    let repositories = sqlx::query_as::<_, Repository>(
        r#"SELECT repo.id,repo.installation_id,repo.owner,repo.name,repo.full_name
           FROM repositories repo JOIN installations i ON i.id=repo.installation_id
           WHERE repo.archived=0 AND i.suspended_at IS NULL
             AND (EXISTS (SELECT 1 FROM runner_pool_repositories membership
                    WHERE membership.repository_id=repo.id)
               OR EXISTS (SELECT 1 FROM runner_pools p WHERE p.repository_id=repo.id)
               OR EXISTS (SELECT 1 FROM workflow_runs wr WHERE wr.repository_id=repo.id)
               OR EXISTS (SELECT 1 FROM runner_pools op WHERE op.scope='organization'
                    AND op.installation_id=repo.installation_id AND op.state!='deleted'))
           ORDER BY repo.id"#,
    )
    .fetch_all(&app.database)
    .await?;
    let mut tokens = HashMap::<i64, Option<String>>::new();
    for repository in repositories {
        let token = if let Some(token) = tokens.get(&repository.installation_id) {
            token.clone()
        } else {
            let token = installation_token(app, repository.installation_id).await?;
            tokens.insert(repository.installation_id, token.clone());
            token
        };
        let Some(token) = token else {
            continue;
        };
        if let Err(error) = sync_repository_workflows(app, &repository, &token).await {
            tracing::warn!(repository = %repository.full_name, error = ?error, "GitHub workflow polling failed for repository");
        }
    }
    confirm_jobs(app, &mut tokens).await
}

/// Populates `repositories` for an organization-scoped pool's installation.
///
/// An organization-scoped pool never selects individual repositories, so nothing calls the
/// API-driven repository sync for the repos it covers. Under webhook delivery this self-heals:
/// every `workflow_run`/`workflow_job` webhook carries the full repository object, and the first
/// one for any new repo creates its `repositories` row (see `upsert_repository_from_webhook` in
/// `gridops-api`). Under polling there is no such event, ever, so without this, a `repositories`
/// row for a repo under this installation would never exist in the first place — and even once
/// it does (this function), it still needs the 4th `OR` branch added to the candidate query below
/// (an organization-scoped pool match by installation) to actually become a polling candidate;
/// the first three branches all assume either explicit repo selection or a repo that's already
/// been polled once, neither of which is true for a brand new repo under an organization scope.
async fn sync_organization_pool_repositories(app: &Reconciler) -> Result<()> {
    if app.config.webhook_delivery_active() {
        return Ok(());
    }
    let installation_ids: Vec<i64> = sqlx::query_scalar(
        r#"SELECT DISTINCT p.installation_id FROM runner_pools p
           JOIN installations i ON i.id=p.installation_id
           WHERE p.scope='organization' AND p.state!='deleted' AND i.suspended_at IS NULL"#,
    )
    .fetch_all(&app.database)
    .await?;
    for installation_id in installation_ids {
        let Some(token) = installation_token(app, installation_id).await? else {
            continue;
        };
        if let Err(error) = sync_installation_repositories(app, installation_id, &token).await {
            tracing::warn!(installation_id, error = ?error, "organization repository discovery failed for installation");
        }
    }
    Ok(())
}

async fn sync_installation_repositories(
    app: &Reconciler,
    installation_id: i64,
    token: &str,
) -> Result<()> {
    let first_page: gridops_core::github::RepositoryPage = app
        .github
        .get("/installation/repositories?per_page=100&page=1", token)
        .await?;
    let expected_total = first_page.total_count;
    let mut repositories = first_page.repositories;
    let last_page = expected_total
        .saturating_add(99)
        .div_euclid(100)
        .clamp(1, 100);
    for page in 2..=last_page {
        let page_data: gridops_core::github::RepositoryPage = app
            .github
            .get(
                &format!("/installation/repositories?per_page=100&page={page}"),
                token,
            )
            .await?;
        repositories.extend(page_data.repositories);
    }
    let now = now_millis();
    for repository in repositories {
        let (owner, name) = repository
            .full_name
            .split_once('/')
            .unwrap_or(("unknown", &repository.full_name));
        sqlx::query(
            r#"INSERT INTO repositories (
              id,installation_id,owner,name,full_name,private,archived,default_branch,
              html_url,last_synced_at,created_at,updated_at
            ) VALUES (?,?,?,?,?,?,?,?,?,?,?,?)
            ON CONFLICT(id) DO UPDATE SET installation_id=excluded.installation_id,
              owner=excluded.owner,name=excluded.name,full_name=excluded.full_name,
              private=excluded.private,archived=excluded.archived,default_branch=excluded.default_branch,
              html_url=excluded.html_url,
              last_synced_at=excluded.last_synced_at,updated_at=excluded.updated_at"#,
        )
        .bind(repository.id)
        .bind(installation_id)
        .bind(owner)
        .bind(name)
        .bind(&repository.full_name)
        .bind(repository.private)
        .bind(repository.archived)
        .bind(&repository.default_branch)
        .bind(&repository.html_url)
        .bind(now)
        .bind(now)
        .bind(now)
        .execute(&app.database)
        .await?;
    }
    Ok(())
}

async fn sync_repository_workflows(
    app: &Reconciler,
    repository: &Repository,
    token: &str,
) -> Result<()> {
    let response: WorkflowRunPage = app
        .github
        .get(
            &format!(
                "/repos/{}/{}/actions/runs?per_page=50",
                repository.owner, repository.name
            ),
            token,
        )
        .await?;
    let now = now_millis();
    let mut job_run_ids = Vec::new();
    let mut seen_run_ids = HashSet::new();
    for run in response
        .workflow_runs
        .iter()
        .filter(|run| matches!(run.status.as_str(), "queued" | "in_progress"))
        .chain(response.workflow_runs.iter().take(5))
    {
        if seen_run_ids.insert(run.id) {
            job_run_ids.push(run.id);
        }
    }
    let runs = &response.workflow_runs;
    retry_when_busy(|| async move {
        let mut transaction = app.database.begin().await?;
        for run in runs {
            upsert_workflow_run(&mut transaction, repository.id, run.clone(), now).await?;
        }
        transaction.commit().await?;
        anyhow::Ok(())
    })
    .await?;
    for run_id in job_run_ids {
        if let Err(error) = sync_run_jobs(app, repository, run_id, token).await {
            tracing::warn!(repository = %repository.full_name, run_id, error = ?error, "GitHub workflow job polling failed");
        }
    }
    refresh_stale_runs(app, repository, token, &seen_run_ids).await
}

/// Runs are only listed while they are among a repository's 50 newest, and
/// completed runs outside the newest five never have their jobs re-polled. A
/// run that finishes after falling out of that window would otherwise keep
/// its jobs `queued` in `GridOps` forever, so a few are revisited each sync.
async fn refresh_stale_runs(
    app: &Reconciler,
    repository: &Repository,
    token: &str,
    just_synced: &HashSet<i64>,
) -> Result<()> {
    let stale = stale_run_ids(&app.database, repository.id, just_synced).await?;
    for run_id in stale {
        let result = app
            .github
            .get::<GitHubWorkflowRun>(
                &format!(
                    "/repos/{}/{}/actions/runs/{run_id}",
                    repository.owner, repository.name
                ),
                token,
            )
            .await;
        match result {
            Ok(run) => {
                let completed = run.status == "completed";
                let mut transaction = app.database.begin().await?;
                upsert_workflow_run(&mut transaction, repository.id, run, now_millis()).await?;
                transaction.commit().await?;
                match sync_run_jobs(app, repository, run_id, token).await {
                    Ok(()) => {
                        if completed {
                            cancel_orphaned_jobs(&app.database, run_id).await?;
                        }
                    }
                    Err(error) => {
                        if completed && github_not_found(&error) {
                            // GitHub no longer lists the run's jobs at all.
                            cancel_orphaned_jobs(&app.database, run_id).await?;
                        } else {
                            tracing::warn!(repository = %repository.full_name, run_id, error = ?error, "GitHub stale workflow job refresh failed");
                        }
                    }
                }
            }
            Err(error) if github_not_found(&error) => {
                close_missing_run(&app.database, run_id).await?;
            }
            Err(error) => {
                tracing::warn!(repository = %repository.full_name, run_id, error = ?error, "GitHub stale workflow run refresh failed");
            }
        }
    }
    Ok(())
}

const STALE_RUN_REFRESH_LIMIT: usize = 10;

/// Unfinished runs (or runs with unfinished jobs) that the latest listing did
/// not cover, least recently refreshed first so every one is eventually seen.
async fn stale_run_ids(
    database: &SqlitePool,
    repository_id: i64,
    just_synced: &HashSet<i64>,
) -> Result<Vec<i64>> {
    let candidates = sqlx::query_scalar::<_, i64>(
        r#"SELECT wr.id FROM workflow_runs wr
           WHERE wr.repository_id=? AND (wr.status<>'completed' OR EXISTS (
             SELECT 1 FROM workflow_jobs wj WHERE wj.run_id=wr.id AND wj.status<>'completed'))
           ORDER BY wr.updated_at,wr.id LIMIT ?"#,
    )
    .bind(repository_id)
    .bind(i64::try_from(STALE_RUN_REFRESH_LIMIT + just_synced.len()).unwrap_or(i64::MAX))
    .fetch_all(database)
    .await?;
    Ok(candidates
        .into_iter()
        .filter(|run_id| !just_synced.contains(run_id))
        .take(STALE_RUN_REFRESH_LIMIT)
        .collect())
}

/// A queued job under a run GitHub reports completed can never run: GitHub
/// finished (or deleted) the run without ever reporting a conclusion for that
/// job. Mark it cancelled so queue views and autoscaling stop counting it.
async fn cancel_orphaned_jobs(database: &SqlitePool, run_id: i64) -> Result<()> {
    let now = now_millis();
    let changed = sqlx::query(
        "UPDATE workflow_jobs
            SET status='completed',conclusion=COALESCE(conclusion,'cancelled'),
                completed_at=COALESCE(completed_at,?),updated_at=?
          WHERE run_id=? AND status<>'completed'",
    )
    .bind(now)
    .bind(now)
    .bind(run_id)
    .execute(database)
    .await?
    .rows_affected();
    if changed > 0 {
        tracing::info!(
            run_id,
            jobs = changed,
            "cancelled orphaned queued jobs of a completed run"
        );
    }
    Ok(())
}

fn github_not_found(error: &anyhow::Error) -> bool {
    error.to_string().contains("(404 Not Found)")
}

/// GitHub deleted the run (retention or manual deletion), so none of its
/// unfinished jobs can still run.
async fn close_missing_run(database: &SqlitePool, run_id: i64) -> Result<()> {
    let now = now_millis();
    let mut transaction = database.begin().await?;
    sqlx::query(
        "UPDATE workflow_runs SET status='completed',conclusion=COALESCE(conclusion,'cancelled'),completed_at=COALESCE(completed_at,?),updated_at=? WHERE id=?",
    )
    .bind(now)
    .bind(now)
    .bind(run_id)
    .execute(&mut *transaction)
    .await?;
    sqlx::query(
        "UPDATE workflow_jobs SET status='completed',conclusion=COALESCE(conclusion,'cancelled'),completed_at=COALESCE(completed_at,?),updated_at=? WHERE run_id=? AND status<>'completed'",
    )
    .bind(now)
    .bind(now)
    .bind(run_id)
    .execute(&mut *transaction)
    .await?;
    transaction.commit().await?;
    Ok(())
}

async fn upsert_workflow_run(
    connection: &mut SqliteConnection,
    repository_id: i64,
    run: GitHubWorkflowRun,
    now: i64,
) -> Result<()> {
    let updated_at = parse_github_date(Some(&run.updated_at)).unwrap_or(now);
    sqlx::query(
            r#"INSERT INTO workflow_runs (
              id,repository_id,workflow_id,workflow_name,run_number,run_attempt,event,status,
              conclusion,head_branch,head_sha,actor_login,html_url,started_at,completed_at,
              github_created_at,github_updated_at,created_at,updated_at
            ) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)
            ON CONFLICT(id) DO UPDATE SET repository_id=excluded.repository_id,
              workflow_id=excluded.workflow_id,workflow_name=excluded.workflow_name,
              run_number=excluded.run_number,run_attempt=excluded.run_attempt,event=excluded.event,
              status=excluded.status,conclusion=excluded.conclusion,head_branch=excluded.head_branch,
              head_sha=excluded.head_sha,actor_login=excluded.actor_login,html_url=excluded.html_url,
              started_at=excluded.started_at,completed_at=excluded.completed_at,
              github_created_at=excluded.github_created_at,
              github_updated_at=excluded.github_updated_at,updated_at=excluded.updated_at
            WHERE excluded.run_attempt>=workflow_runs.run_attempt"#,
        )
        .bind(run.id)
        .bind(repository_id)
        .bind(run.workflow_id)
        .bind(
            run.name
                .or(run.display_title)
                .unwrap_or_else(|| "Workflow".into()),
        )
        .bind(run.run_number)
        .bind(run.run_attempt)
        .bind(run.event)
        .bind(&run.status)
        .bind(run.conclusion)
        .bind(run.head_branch)
        .bind(run.head_sha)
        .bind(run.actor.map(|actor| actor.login))
        .bind(run.html_url)
        .bind(parse_github_date(run.run_started_at.as_deref()))
        .bind((run.status == "completed").then_some(updated_at))
        .bind(parse_github_date(Some(&run.created_at)).unwrap_or(now))
        .bind(updated_at)
        .bind(now)
        .bind(now)
        .execute(&mut *connection)
        .await?;
    // A newer attempt means the earlier ones are over (#33).
    gridops_core::finish_earlier_attempts(&mut *connection, run.id, now).await?;
    Ok(())
}

/// Records every job of `run_id` as GitHub lists it, the jobs of earlier
/// attempts included (`filter=all`). With GitHub's default, only the newest
/// attempt's jobs are listed, so after a re-run an earlier attempt's job whose
/// completion had been missed was never seen again and stayed queued or in
/// progress (#33).
async fn sync_run_jobs(
    app: &Reconciler,
    repository: &Repository,
    run_id: i64,
    token: &str,
) -> Result<()> {
    for page in 1..=100 {
        let response: WorkflowJobPage = app
            .github
            .get(
                &format!(
                    "/repos/{}/{}/actions/runs/{run_id}/jobs?filter=all&per_page=100&page={page}",
                    repository.owner, repository.name
                ),
                token,
            )
            .await?;
        let final_page = response.jobs.len() < 100;
        let now = now_millis();
        let jobs = &response.jobs;
        retry_when_busy(|| async move {
            // upsert_workflow_job reads before it writes: take the write lock first (#376).
            let mut transaction = app.database.begin_with("BEGIN IMMEDIATE").await?;
            for job in jobs {
                upsert_workflow_job(&mut transaction, job, now).await?;
            }
            gridops_core::finish_earlier_attempts(&mut *transaction, run_id, now).await?;
            transaction.commit().await?;
            anyhow::Ok(())
        })
        .await?;
        for job in &response.jobs {
            associate_runner_with_job(
                &app.database,
                job.id,
                &job.status,
                job.runner_id,
                job.runner_name.as_deref(),
                now,
            )
            .await?;
        }
        if final_page {
            break;
        }
    }
    Ok(())
}

/// Records a job as GitHub reported it at `now`.
async fn upsert_workflow_job(
    connection: &mut SqliteConnection,
    job: &GitHubWorkflowJob,
    now: i64,
) -> Result<()> {
    // The category is bound for a new row only: the `ON CONFLICT` update
    // below never touches it (#197, W-15), so a job row that already exists
    // is not classified again. The classifier reads the run's workflow name
    // and repository on this same connection.
    let exists = sqlx::query("SELECT 1 FROM workflow_jobs WHERE id=?")
        .bind(job.id)
        .fetch_optional(&mut *connection)
        .await?
        .is_some();
    let category = if exists {
        None
    } else {
        category_for_insert(
            &mut *connection,
            &NewJob {
                job_name: Some(&job.name),
                labels: &job.labels,
                origin: JobOrigin::GitHubRun(job.run_id),
            },
            now,
        )
        .await
    };
    sqlx::query(concat!(
        r#"INSERT INTO workflow_jobs (
          id,run_id,name,status,conclusion,runner_id,runner_name,runner_group_id,
          runner_group_name,labels,html_url,started_at,completed_at,created_at,updated_at,
          category
        ) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)
        ON CONFLICT(id) DO UPDATE SET run_id=excluded.run_id,name=excluded.name,
          status=excluded.status,conclusion=excluded.conclusion,runner_id=excluded.runner_id,
          runner_name=excluded.runner_name,runner_group_id=excluded.runner_group_id,
          runner_group_name=excluded.runner_group_name,labels=excluded.labels,
          html_url=excluded.html_url,started_at=excluded.started_at,
          completed_at=excluded.completed_at,updated_at="#,
        gridops_core::job_reported_at!()
    ))
    .bind(job.id)
    .bind(job.run_id)
    .bind(&job.name)
    .bind(&job.status)
    .bind(&job.conclusion)
    .bind(job.runner_id)
    .bind(&job.runner_name)
    .bind(job.runner_group_id)
    .bind(&job.runner_group_name)
    .bind(serde_json::to_string(&job.labels)?)
    .bind(&job.html_url)
    .bind(parse_github_date(job.started_at.as_deref()))
    .bind(parse_github_date(job.completed_at.as_deref()))
    .bind(parse_github_date(job.started_at.as_deref()).unwrap_or(now))
    .bind(now)
    .bind(category.map(|category| category.as_str()))
    .execute(&mut *connection)
    .await?;
    gridops_core::record_job_report(&mut *connection, job.id, job.run_attempt, now).await?;
    Ok(())
}

/// How long a job may be open with no word from GitHub before the job check
/// asks GitHub about it, and how long before it asks again: the age at which
/// the Overview raises "Jobs have been waiting for over five minutes", so the
/// job that alert names has been confirmed with GitHub by the time it shows,
/// or within a sync of it. Webhooks and the poll keep jobs of the runs they
/// see confirmed, so in a healthy queue the check asks about almost nothing.
const JOB_CHECK_AGE_MS: i64 = 5 * 60 * 1_000;

/// Most jobs the check asks GitHub about per sync, one request each. At the
/// default sync interval (60 s) that is at most 600 requests an hour, 1,200
/// at the shortest (30 s), against the 5,000 an hour an installation token is
/// allowed at least; the requests are made one after another, never in
/// parallel. A backlog of stale rows clears at this rate too.
const JOB_CHECK_LIMIT: i64 = 10;

/// How long after a job was finished here without a conclusion the job check
/// still asks GitHub for one: the window of the Overview's per-machine pass
/// rates, the one place such a job is counted (as neither passed nor failed).
/// The check reaches such a job within a few syncs, so the window only
/// matters when GitHub cannot be asked for that long, or keeps answering
/// without a conclusion; then the job stops taking a place in the check.
const CONCLUSION_CHECK_WINDOW_MS: i64 = 7 * 24 * 60 * 60 * 1_000;

#[derive(Debug, FromRow)]
struct UnconfirmedJob {
    id: i64,
    installation_id: i64,
    owner: String,
    name: String,
    /// Already `completed` here, without a conclusion: the check is only for
    /// how it ended.
    closed: bool,
}

/// Jobs GitHub has said nothing about for [`JOB_CHECK_AGE_MS`] and that were
/// not asked about within it either, at most `limit`. Open jobs come first:
/// jobs of unfinished runs before jobs of finished ones (only the first can
/// hold up the queue), waiting jobs before running ones, oldest first, so the
/// job the queue alert names is checked first. The room left goes to jobs
/// finished here without a conclusion in the last
/// [`CONCLUSION_CHECK_WINDOW_MS`] (an earlier attempt's job finished when a
/// re-run appeared), oldest first. Two queries rather than one with `OR`, so
/// each is served by its own partial index instead of a scan of every job.
async fn unconfirmed_jobs(
    database: &SqlitePool,
    now: i64,
    limit: i64,
) -> Result<Vec<UnconfirmedJob>> {
    let before = now - JOB_CHECK_AGE_MS;
    let mut jobs = sqlx::query_as::<_, UnconfirmedJob>(
        r#"SELECT wj.id,repo.installation_id,repo.owner,repo.name,0 AS closed
           FROM workflow_jobs wj
           JOIN workflow_runs wr ON wr.id=wj.run_id
           JOIN repositories repo ON repo.id=wr.repository_id
           JOIN installations i ON i.id=repo.installation_id
           LEFT JOIN workflow_job_sync sync ON sync.job_id=wj.id
           WHERE wj.status<>'completed' AND i.suspended_at IS NULL
             AND wj.created_at<? AND COALESCE(sync.confirmed_at,0)<?
             AND COALESCE(sync.checked_at,0)<?
           ORDER BY CASE WHEN wr.status<>'completed' THEN 0 ELSE 1 END,
             CASE WHEN wj.status='in_progress' THEN 1 ELSE 0 END,
             wj.created_at,wj.id
           LIMIT ?"#,
    )
    .bind(before)
    .bind(before)
    .bind(before)
    .bind(limit)
    .fetch_all(database)
    .await?;
    let room = limit.saturating_sub(i64::try_from(jobs.len())?);
    if room > 0 {
        jobs.extend(
            sqlx::query_as::<_, UnconfirmedJob>(
                r#"SELECT wj.id,repo.installation_id,repo.owner,repo.name,1 AS closed
                   FROM workflow_jobs wj
                   JOIN workflow_runs wr ON wr.id=wj.run_id
                   JOIN repositories repo ON repo.id=wr.repository_id
                   JOIN installations i ON i.id=repo.installation_id
                   LEFT JOIN workflow_job_sync sync ON sync.job_id=wj.id
                   WHERE wj.status='completed' AND wj.conclusion IS NULL
                     AND COALESCE(wj.completed_at,wj.updated_at)>=?
                     AND i.suspended_at IS NULL
                     AND wj.created_at<? AND COALESCE(sync.confirmed_at,0)<?
                     AND COALESCE(sync.checked_at,0)<?
                   ORDER BY wj.created_at,wj.id
                   LIMIT ?"#,
            )
            .bind(now - CONCLUSION_CHECK_WINDOW_MS)
            .bind(before)
            .bind(before)
            .bind(before)
            .bind(room)
            .fetch_all(database)
            .await?,
        );
    }
    Ok(jobs)
}

/// Asks GitHub (`GET /repos/{owner}/{repo}/actions/jobs/{id}`) about open jobs
/// it has not reported on lately and records the answer (#33, #34). This
/// catches what the source fix cannot: a completion missed for any other
/// reason, rows recorded before attempts were stored, and runs the poll no
/// longer lists. A job GitHub no longer has (404) can never run and is
/// cancelled, as a deleted run's jobs are. `tokens` caches installation tokens
/// for the sync.
///
/// With the room the open jobs leave, it also asks about jobs finished here
/// without a conclusion (an earlier attempt's job finished when a re-run
/// appeared), so how they ended is recorded even when their run is not polled
/// again. Once such a job has a conclusion it is not asked about again.
async fn confirm_jobs(app: &Reconciler, tokens: &mut HashMap<i64, Option<String>>) -> Result<()> {
    let jobs = unconfirmed_jobs(&app.database, now_millis(), JOB_CHECK_LIMIT).await?;
    for job in jobs {
        let token = if let Some(token) = tokens.get(&job.installation_id) {
            token.clone()
        } else {
            let token = installation_token(app, job.installation_id)
                .await
                .unwrap_or_else(|error| {
                    tracing::warn!(installation_id = job.installation_id, error = ?error, "no GitHub token to check jobs with");
                    None
                });
            tokens.insert(job.installation_id, token.clone());
            token
        };
        let Some(token) = token else {
            continue;
        };
        let now = now_millis();
        sqlx::query(
            "INSERT INTO workflow_job_sync (job_id,checked_at) VALUES (?,?)
             ON CONFLICT(job_id) DO UPDATE SET checked_at=excluded.checked_at",
        )
        .bind(job.id)
        .bind(now)
        .execute(&app.database)
        .await?;
        let result = app
            .github
            .get::<GitHubWorkflowJob>(
                &format!("/repos/{}/{}/actions/jobs/{}", job.owner, job.name, job.id),
                &token,
            )
            .await;
        match result {
            Ok(remote) => {
                let mut connection = app.database.acquire().await?;
                upsert_workflow_job(&mut connection, &remote, now).await?;
                gridops_core::finish_earlier_attempts(&mut *connection, remote.run_id, now).await?;
                drop(connection);
                if job.closed {
                    // The job was over here already, so the answer says
                    // nothing about its runner now: the runner may have
                    // taken the new attempt's job since.
                    tracing::info!(job_id = job.id, conclusion = ?remote.conclusion, "recorded how a job finished here ended");
                } else {
                    associate_runner_with_job(
                        &app.database,
                        remote.id,
                        &remote.status,
                        remote.runner_id,
                        remote.runner_name.as_deref(),
                        now,
                    )
                    .await?;
                    tracing::info!(job_id = job.id, status = %remote.status, "checked an open job with GitHub");
                }
            }
            Err(error) if github_not_found(&error) => {
                sqlx::query(
                    "UPDATE workflow_jobs SET status='completed',conclusion=COALESCE(conclusion,'cancelled'),completed_at=COALESCE(completed_at,?),updated_at=? WHERE id=? AND (status<>'completed' OR conclusion IS NULL)",
                )
                .bind(now)
                .bind(now)
                .bind(job.id)
                .execute(&app.database)
                .await?;
                gridops_core::record_job_report(&app.database, job.id, None, now).await?;
                tracing::info!(job_id = job.id, "cancelled a job GitHub no longer has");
            }
            Err(error) => {
                tracing::warn!(job_id = job.id, error = ?error, "could not check a job with GitHub");
            }
        }
    }
    Ok(())
}

fn parse_github_date(value: Option<&str>) -> Option<i64> {
    value
        .and_then(|date| chrono::DateTime::parse_from_rfc3339(date).ok())
        .map(|date| date.timestamp_millis())
}

async fn next_bitbucket_connection(
    app: &Reconciler,
    pool_id: &str,
) -> Result<Option<BitbucketPoolConnection>> {
    Ok(sqlx::query_as(
        r#"SELECT connection.id,connection.workspace,connection.workspace_uuid,connection.access_token_key
           FROM runner_pool_bitbucket_connections membership
           JOIN bitbucket_connections connection ON connection.id=membership.connection_id
           WHERE membership.pool_id=?
             AND NOT EXISTS (
               SELECT 1 FROM runners runner
               WHERE runner.pool_id=membership.pool_id
                 AND runner.ci_platform='bitbucket'
                 AND runner.bitbucket_connection_id=connection.id
                 AND runner.deleted_at IS NULL
                 AND runner.status IN ('starting','online','idle','busy','paused','stopped')
             )
           ORDER BY membership.created_at,connection.id LIMIT 1"#,
    )
    .bind(pool_id)
    .fetch_optional(&app.database)
    .await?)
}

/// Bitbucket labels for a pool's runner. Bitbucket requires `self.hosted` and
/// the runner's OS on every self-hosted runner (it resolves the runner type
/// from them and refuses the registration otherwise), and steps target runners
/// with `runs-on: [self.hosted, macos, ...]`. `GridOps` runs Bitbucket runners
/// only on the macOS host, so the OS is always `macos`.
fn bitbucket_runner_labels(pool_name: &str, labels: &[String]) -> Result<Vec<String>> {
    let mut output = vec![
        "self.hosted".to_owned(),
        "macos".to_owned(),
        format!("gridops.{}", pool_name.replace('-', ".")),
    ];
    output.extend(
        labels
            .iter()
            .filter(|label| label.as_str() != pool_name)
            .cloned(),
    );
    output.sort();
    output.dedup();
    anyhow::ensure!(
        output.len() <= 10
            && output.iter().all(|label| {
                !label.is_empty()
                    && label.chars().all(|character| {
                        character.is_ascii_lowercase()
                            || character.is_ascii_digit()
                            || character == '.'
                    })
            }),
        "Bitbucket runner labels must use lowercase letters, numbers, and dots; at most 10 are allowed."
    );
    Ok(output)
}

/// Starts the runner that the first of `starts` asks for. `None` when it has no
/// place in the pool ([`per_run::has_place`]).
async fn start_next(
    app: &Reconciler,
    view: &ManagerView,
    pool: &Pool,
    builtin_enabled: bool,
    starts: &[RunnerPurpose],
    starting: &mut per_run::Starting<'_>,
    rebalanced: &mut i64,
) -> Result<Option<ProvisionAttempt>> {
    let Some(purpose) = starts.first() else {
        return Ok(None);
    };
    if !per_run::has_place(app, view, pool, builtin_enabled, starts, starting).await? {
        return Ok(None);
    }
    let attempt = provision(app, view, pool, builtin_enabled, purpose, starting).await?;
    let full_provider = match &attempt {
        ProvisionAttempt::Deferred {
            full_provider: Some(provider),
            ..
        } => Some(provider.clone()),
        // A warm runner of the pool's own may hold the Mac's slot.
        ProvisionAttempt::Deferred { reason, .. }
            if starting.makes_way && in_tart_line(reason.as_deref(), None) =>
        {
            Some("tart".to_owned())
        }
        _ => None,
    };
    // An idle runner parked on a repository without work does not make
    // the host full: reclaim its slot and retry straight away.
    // Rebalancing waits for the pool to reach its desired size, which
    // a full host never allows, so it cannot free the slot itself.
    if starting.kind == PassKind::Normal
        && let Some(provider) = &full_provider
    {
        let made_room = if *purpose == RunnerPurpose::Plain && !starting.makes_way {
            let current = runners(app, &pool.id).await?;
            evict_surplus_runner(app, view, pool, &current, Some(provider)).await? > 0
        } else {
            let room = per_run::Room::Provider(provider);
            // Only the host is full, unless the pool has no place either.
            let for_place = starting.makes_way.then_some((purpose, starting.withheld));
            let lookups = &mut starting.lookups;
            per_run::make_room(app, view, pool, starting.demand, room, for_place, lookups).await?
                == per_run::Freed::One
        };
        if made_room {
            if starting.makes_way {
                starting.made_places += 1;
            } else {
                *rebalanced += 1;
            }
            return Ok(Some(
                provision(app, view, pool, builtin_enabled, purpose, starting).await?,
            ));
        }
    }
    Ok(Some(attempt))
}

/// The pool's plain runners in service, by the index whatever the planner's
/// statistics say. Binds the pool.
const ACTIVE_PLAIN_RUNNERS: &str = "SELECT COUNT(*) FROM runners INDEXED BY runners_pool_status_idx
      WHERE pool_id=? AND deleted_at IS NULL AND target_run_id IS NULL
       AND status IN ('starting','online','idle','busy','paused','stopped')";

async fn active_plain_runners(database: &SqlitePool, pool_id: &str) -> Result<i64> {
    Ok(sqlx::query_scalar(ACTIVE_PLAIN_RUNNERS)
        .bind(pool_id)
        .fetch_one(database)
        .await?)
}

/// Starts one runner for the pool, for any job or for one run (#409), on the
/// built-in host or a fleet machine as the pool's fleet platforms and placement
/// say.
async fn provision(
    app: &Reconciler,
    view: &ManagerView,
    pool: &Pool,
    builtin_enabled: bool,
    purpose: &RunnerPurpose,
    starting: &mut per_run::Starting<'_>,
) -> Result<ProvisionAttempt> {
    use gridops_core::fleet::targets::Placement;
    let run = match purpose {
        RunnerPurpose::Plain => None,
        RunnerPurpose::Run(run) => Some(run),
    };
    // Asked again where the runner is recorded; here it saves the manager or
    // the fleet a request for capacity nobody uses.
    if let Some(run) = run
        && !per_run::needs_runner(app, starting.demand, run).await?
    {
        return Ok(ProvisionAttempt::NoDemand);
    }
    let all_profiles = fleet::profiles(app, &pool.id).await?;
    let mut profiles = all_profiles.as_slice();
    // A plain start for one job goes to a platform that runs the job, or to the
    // built-in host if none does, whatever the pool lacks most (#432).
    let for_a_job = run.is_none().then(|| starting.asked_for(None)).flatten();
    let serving;
    if let Some((_, labels)) = for_a_job {
        serving = fleet::profiles_for(pool, profiles, labels);
        profiles = &serving;
    }
    let mut chosen = match run {
        None => fleet::choose_profile(app, pool, profiles)
            .await?
            .map(|(profile, behind)| (profile, behind || for_a_job.is_some())),
        Some(run) => fleet::run_profile(app, pool, builtin_enabled, profiles, run)
            .await?
            .map(|profile| (profile, true)),
    };
    // Requests were withdrawn, and the pool is gone over once more: made now, a plain
    // one would be in line before those of the runs (#472).
    if run.is_none() && app.early.asks_again() {
        return Ok(ProvisionAttempt::NoDemand);
    }
    // A platform that a run before this start waits for gets no plain request, and
    // while any run waits, one that has its one such request waiting gets no
    // other: the runner is for another platform that is behind, or for none.
    let others;
    if run.is_none()
        && let Some((profile, _)) = chosen
    {
        let asked = per_run::platforms_asked(app, pool, starting).await?;
        let has_its_request = |profile: &gridops_core::fleet::targets::Profile| {
            let (placement, host) = platform_placement(pool, builtin_enabled, profile);
            asked.contains(&profile.id) && (placement == Placement::Machines || !host)
        };
        if has_its_request(profile) {
            others = profiles
                .iter()
                .filter(|profile| !has_its_request(profile))
                .cloned()
                .collect::<Vec<_>>();
            profiles = &others;
            chosen = fleet::choose_profile(app, pool, profiles)
                .await?
                .map(|(profile, behind)| (profile, behind || for_a_job.is_some()))
                .filter(|(_, behind)| *behind);
            if chosen.is_none() {
                return Ok(ProvisionAttempt::NoDemand);
            }
        }
    }
    let Some((profile, behind)) = chosen else {
        // A run's jobs that no machine's platform runs are for the built-in
        // host, unless the pool runs on machines only.
        if machines_only(&all_profiles) {
            return Ok(ProvisionAttempt::NoDemand);
        }
        return provision_on_host(app, view, pool, builtin_enabled, run, starting).await;
    };
    let (placement, host) = platform_placement(pool, builtin_enabled, profile);
    // A fleet runner without queued work only sits on a repository holding
    // machine capacity, and the desired count can stay high while a job no
    // platform can run stays queued. Above the pool's minimum, start fleet
    // runners only for platforms that are behind.
    if !behind && placement == Placement::Machines {
        let active = active_plain_runners(&app.database, &pool.id).await?;
        if active >= pool.min_count {
            return Ok(ProvisionAttempt::NoDemand);
        }
    }
    let on_machine = async |starting: &mut per_run::Starting<'_>| {
        fleet::provision(app, pool, profiles, profile, run, starting).await
    };
    // The start may have no place yet: a warm runner gives way for it here, or
    // on the built-in host once that has admitted it.
    if placement == Placement::Machines || !host {
        return if per_run::make_way_on_machines(app, view, pool, profile, run, starting).await? {
            on_machine(starting).await
        } else {
            Ok(ProvisionAttempt::NoDemand)
        };
    }
    match placement {
        Placement::Machines | Placement::MachinesFirst => {
            if fleet::machine_ready(app, pool, profile, run).await?
                && per_run::make_way_on_machines(app, view, pool, profile, run, starting).await?
            {
                on_machine(starting).await
            } else {
                provision_on_host(app, view, pool, builtin_enabled, run, starting).await
            }
        }
        Placement::HostFirst => {
            let attempt =
                provision_on_host(app, view, pool, builtin_enabled, run, starting).await?;
            if (matches!(
                attempt,
                ProvisionAttempt::Deferred { .. } | ProvisionAttempt::Refused
            ) || ((run.is_some() || for_a_job.is_some())
                && matches!(attempt, ProvisionAttempt::NoDemand)))
                && fleet::machine_ready(app, pool, profile, run).await?
                && per_run::make_way_on_machines(app, view, pool, profile, run, starting).await?
            {
                return on_machine(starting).await;
            }
            Ok(attempt)
        }
    }
}

/// Whether [`provision`] can start a runner for one run now.
enum RunStart {
    /// On a machine or the built-in host.
    Possible,
    /// On machines only.
    PossibleOnMachines {
        platform: String,
        /// The start requests there with a later turn ([`per_run::requests_behind`]).
        behind: Vec<String>,
        /// The machines, when none has room: an idle runner there has to make it.
        full: Option<Vec<String>>,
    },
    /// On the built-in host with this provider, if the host admits it: whether it
    /// has room only shows when it is asked.
    PossibleOnHost(String),
    /// The run needs no runner, or nothing that runs its jobs is in reach or
    /// free.
    Impossible,
}

/// What [`provision`] would do for `run`, as far as that shows without asking
/// the manager or a machine for capacity. A full pool gives up a warm runner
/// only for a start that is possible.
async fn run_start(
    app: &Reconciler,
    view: &ManagerView,
    pool: &Pool,
    builtin_enabled: bool,
    run: &RunTarget,
    starting: &mut per_run::Starting<'_>,
) -> Result<RunStart> {
    use gridops_core::fleet::targets::{self, Placement};
    if !per_run::needs_runner(app, starting.demand, run).await? {
        return Ok(RunStart::Impossible);
    }
    let on_host = || {
        let (providers, _) = reachable_providers(view, pool, builtin_enabled);
        let labels = serde_json::from_str::<Vec<String>>(&pool.labels).unwrap_or_default();
        match compatible_runner_provider(&providers, &run.labels, &labels, pool.exclusive_labels)
            .as_deref()
        {
            Some(provider) if !starting.refused.contains(provider) => {
                RunStart::PossibleOnHost(provider.to_owned())
            }
            _ => RunStart::Impossible,
        }
    };
    let profiles = fleet::profiles(app, &pool.id).await?;
    let Some(profile) = fleet::run_profile(app, pool, builtin_enabled, &profiles, run).await?
    else {
        return Ok(if machines_only(&profiles) {
            RunStart::Impossible
        } else {
            on_host()
        });
    };
    let (placement, host) = platform_placement(pool, builtin_enabled, profile);
    if placement == Placement::Machines || !host {
        let Some(behind) = per_run::requests_behind(app, pool, &profile.id, run, starting).await?
        else {
            return Ok(RunStart::Impossible);
        };
        let (machines, has_room) = targets::platform_machines(&app.database, profile).await?;
        return Ok(RunStart::PossibleOnMachines {
            platform: profile.id.clone(),
            behind,
            full: (!has_room).then_some(machines),
        });
    }
    // The machine takes it at the latest once the host has refused it.
    if fleet::machine_ready(app, pool, profile, Some(run)).await? {
        return Ok(RunStart::Possible);
    }
    Ok(on_host())
}

/// Whether the built-in host may admit a runner of `provider` now, as far as that
/// shows without asking it to: not on the Mac while another start runs there
/// (`tart_lane`) or every VM slot is taken. A manager that can't say counts as
/// one that may.
async fn host_may_admit(app: &Reconciler, pool: &Pool, provider: &str) -> bool {
    if provider != "tart" {
        return true;
    }
    if app.tart.claimed() {
        return false;
    }
    // Only a VM takes a slot.
    if pool.macos_runtime == "native" {
        return true;
    }
    match vm_slots(app).await {
        Ok(slots) => slots.is_none_or(tart_lane::SlotView::any_free),
        Err(error) => {
            tracing::debug!(error = ?error, "could not read the Mac's VM slots");
            true
        }
    }
}

/// The Mac's VM slots as the manager reports them; `None` without a report.
async fn vm_slots(app: &Reconciler) -> Result<Option<tart_lane::SlotView>> {
    Ok(tart_lane::SlotView::from_report(
        &vm_slots_report(app).await?,
    ))
}

/// The manager's report of the Mac's VM slots and the line for them; `Null`
/// without one.
async fn vm_slots_report(app: &Reconciler) -> Result<Value> {
    let mut view = manager_request::<Value>(app, Method::GET, "v1/vm-slots", None).await?;
    Ok(view.get_mut("vmSlots").map(Value::take).unwrap_or_default())
}

/// Where a platform's runners start now, and whether the built-in host can start
/// them. With that host off a Linux platform runs on machines only, whatever
/// placement was saved.
fn platform_placement(
    pool: &Pool,
    builtin_enabled: bool,
    profile: &gridops_core::fleet::targets::Profile,
) -> (gridops_core::fleet::targets::Placement, bool) {
    let os = profile.input.execution_os;
    (
        builtin_host::effective_placement(builtin_enabled, os, profile.input.placement),
        fleet::host_serves(pool, profile) && builtin_host::host_may_serve(builtin_enabled, os),
    )
}

/// Whether the built-in host is one of those the pool starts runners on.
async fn starts_on_the_host(app: &Reconciler, pool: &Pool, builtin_enabled: bool) -> Result<bool> {
    use gridops_core::fleet::targets::Placement;
    if builtin_host::host_providers(builtin_enabled, pool_providers(pool)).is_empty() {
        return Ok(false);
    }
    let profiles = fleet::profiles(app, &pool.id).await?;
    Ok(!machines_only(&profiles)
        || profiles.iter().any(|profile| {
            let (placement, host) = platform_placement(pool, builtin_enabled, profile);
            host && placement != Placement::Machines
        }))
}

/// Whether the pool runs on machines only, so that the built-in host takes none
/// of the jobs no machine's platform runs.
fn machines_only(profiles: &[gridops_core::fleet::targets::Profile]) -> bool {
    profiles
        .iter()
        .any(|profile| profile.input.placement == gridops_core::fleet::targets::Placement::Machines)
}

/// The providers the built-in host can start the pool's runners with now, and
/// the first it could not reach this pass, if any.
fn reachable_providers(
    view: &ManagerView,
    pool: &Pool,
    builtin_enabled: bool,
) -> (Vec<String>, Option<String>) {
    // The manager would refuse Docker while the host is off; do not ask.
    let mut providers = builtin_host::host_providers(builtin_enabled, pool_providers(pool));
    // Nor a provider it could not reach this pass: it would only refuse.
    let unavailable = providers
        .iter()
        .find(|provider| view.provider_unavailable(provider))
        .cloned();
    providers.retain(|provider| !view.provider_unavailable(provider));
    (providers, unavailable)
}

/// Records a runner the built-in host was asked for: only if the pool may still
/// get one (#402, and its maximum) and, for a run's runner, only if the run still
/// needs it (#409). The host's own budget is kept by the capacity lease the
/// runner already has. Binds the runner's columns, its run and label, and the pool.
const INSERT_HOST_RUNNER: &str = concat!(
    "INSERT INTO runners (id,pool_id,target_repository_id,name,provider,ci_platform,bitbucket_connection_id,gitlab_connection_id,os,architecture,status,ephemeral,configuration_version,runtime,created_at,updated_at,target_run_id,target_run_label)
     SELECT ?,?,?,?,?,?,?,?,?,?,'starting',?,?,?,?,?,wanted.run_id,wanted.label
       FROM (SELECT ? AS run_id,? AS label) wanted
      WHERE ",
    gridops_core::pool_takes_a_runner!("?", "wanted.run_id IS NOT NULL"),
    " AND (wanted.run_id IS NULL OR ",
    gridops_core::run_needs_runner!("wanted.run_id", "wanted.label"),
    ")"
);

async fn provision_on_host(
    app: &Reconciler,
    view: &ManagerView,
    pool: &Pool,
    builtin_enabled: bool,
    run: Option<&RunTarget>,
    starting: &mut per_run::Starting<'_>,
) -> Result<ProvisionAttempt> {
    let runner_id = uuid::Uuid::new_v4().to_string();
    let suffix = uuid::Uuid::new_v4().simple().to_string()[..8].to_owned();
    let runner_name = format!("{}-{suffix}", pool.name);
    // What the one run or job that the start is for needs (#409, #432).
    let asked_for = starting.asked_for(run);
    let target_repository = if pool.scope == "repository" {
        Some(match asked_for {
            Some((repository, _)) => per_run::repository(app, repository).await?,
            None => next_runner_repository(&app.database, &pool.id, pool.queue_scale_factor)
                .await?
                .context("runner pool has no available repositories")?,
        })
    } else {
        None
    };
    let (providers, unavailable) = reachable_providers(view, pool, builtin_enabled);
    if providers.is_empty() {
        // The host cannot start the runner now, as when it has no room: the
        // pool waits, and a host-first pool falls back to a ready fleet
        // machine. It is not "nothing to do". For a run it is only that run's
        // jobs that wait: the pool may have others for its machines (#409).
        if asked_for.is_none()
            && let Some(provider) = unavailable
        {
            return Ok(ProvisionAttempt::Deferred {
                reason: Some(format!(
                    "[provider_unavailable]: {}",
                    view.unavailable_reason(&provider)
                )),
                full_provider: None,
                provider: None,
            });
        }
        return Ok(ProvisionAttempt::NoDemand);
    }
    let labels = serde_json::from_str::<Vec<String>>(&pool.labels).unwrap_or_default();
    // A pool with a GitLab connection runs GitLab runners (#139). A run is
    // always GitHub's (#409), and so is a job that a start is for.
    let gitlab_connection = if asked_for.is_some() {
        None
    } else {
        gitlab_lifecycle::next_connection(app, &pool.id).await?
    };
    let pending_bitbucket_connection = if gitlab_connection.is_some() || asked_for.is_some() {
        None
    } else {
        next_bitbucket_connection(app, &pool.id).await?
    };
    let provider = if let Some((_, asked)) = asked_for {
        // `None` when the one that runs the job is out of reach: the
        // pool's other jobs go on.
        let Some(provider) =
            compatible_runner_provider(&providers, asked, &labels, pool.exclusive_labels)
        else {
            return Ok(ProvisionAttempt::NoDemand);
        };
        provider
    } else if pending_bitbucket_connection.is_some() && providers.iter().any(|item| item == "tart")
    {
        "tart".to_owned()
    } else {
        next_runner_provider(
            &app.database,
            &pool.id,
            target_repository
                .as_ref()
                .map(|repository| repository.repository_id),
            &providers,
            &labels,
            pool.queue_scale_factor,
        )
        .await?
        .context("runner pool has no configured providers")?
    };
    if starting.refused.contains(&provider) {
        return Ok(ProvisionAttempt::Refused);
    }
    let bitbucket_connection = (provider == "tart")
        .then_some(pending_bitbucket_connection)
        .flatten();
    let mut plan = gridops_core::ProvisioningPlan::for_selected_provider(
        &provider,
        if gitlab_connection.is_some() {
            gridops_core::fleet::CiPlatform::Gitlab
        } else if bitbucket_connection.is_some() {
            gridops_core::fleet::CiPlatform::Bitbucket
        } else {
            gridops_core::fleet::CiPlatform::Github
        },
        &pool.mode,
        pool.ephemeral,
        &pool.macos_runtime,
        &pool.docker_image,
        &pool.tart_image,
    );
    // A GitLab Docker runner needs a gitlab-runner image; the stock GitHub
    // runner image cannot run it. A pool with no Docker image of its own gets
    // the pinned one (D147-1). A Tart start keeps the pool's Tart image.
    if gitlab_connection.is_some() && provider == "docker" {
        plan.image = gridops_core::fleet::targets::docker_runner_image(&pool.docker_image, true);
    }
    let platform = plan.platform;
    let runner_ephemeral = plan.ephemeral;
    // A Tart start runs beside the pass, one at a time (see `tart_lane`), so
    // the pools after it, Docker's among them, do not wait for it. While one
    // runs, no other Tart runner is asked for: the manager would hold that
    // admission until the running start ended.
    let tart_claim = if provider == "tart" {
        let Some(claim) = app.tart.claim() else {
            app.tart.hold_back();
            return Ok(ProvisionAttempt::HeldBack);
        };
        Some(claim)
    } else {
        None
    };
    let admission = reserve_runner_capacity(
        app,
        &runner_id,
        &pool.id,
        &provider,
        &plan.runtime,
        pool.cpu_limit,
        pool.memory_limit_mb,
    )
    .await?;
    let Some(capacity_lease) = admission.lease_id else {
        return Ok(ProvisionAttempt::Deferred {
            full_provider: host_capacity_exhausted(admission.reason.as_deref())
                .then(|| provider.clone()),
            reason: admission.reason,
            provider: Some(provider),
        });
    };
    if run.is_some() {
        app.kept_places.host_admits(pool);
    }
    if starting.makes_way {
        let made = per_run::make_way(app, view, pool, run, per_run::Room::Anywhere, starting).await;
        if !matches!(made, Ok(true)) {
            release_runner_capacity(app, &capacity_lease).await;
        }
        if !made? {
            return Ok(ProvisionAttempt::NoDemand);
        }
    }
    let now = now_millis();
    let (runner_os, runner_architecture) = if provider == "tart" {
        ("macOS", "ARM64")
    } else {
        ("linux", gridops_core::runner_arch_label())
    };
    // The pass loaded the pool earlier, so the insert itself asks whether it
    // may still get a runner: one recorded after the pool was marked would
    // start for a pool whose deletion no longer looks for it (#402). It counts
    // the pool's runners against its maximum and the run's against its jobs
    // too, so that no other pass, pool or process adds one between the count
    // and the row (#409).
    let insert = sqlx::query(INSERT_HOST_RUNNER)
        .bind(&runner_id)
        .bind(&pool.id)
        .bind(
            (platform == "github")
                .then(|| {
                    target_repository
                        .as_ref()
                        .map(|repository| repository.repository_id)
                })
                .flatten(),
        )
        .bind(&runner_name)
        .bind(&provider)
        .bind(platform)
        .bind(
            bitbucket_connection
                .as_ref()
                .map(|connection| &connection.id),
        )
        .bind(gitlab_connection.as_ref().map(|connection| &connection.id))
        .bind(runner_os)
        .bind(runner_architecture)
        .bind(runner_ephemeral)
        .bind(pool.configuration_version)
        .bind(&plan.runtime)
        .bind(now)
        .bind(now)
        .bind(run.map(|run| run.run_id))
        .bind(run.map(|run| run.label.as_str()))
        .bind(&pool.id);
    let recorded = per_run::record_on_host(app, starting.demand, run, insert).await;
    if !matches!(recorded, Ok(true))
        && gridops_core::failure_cleanup(true, false, false).release_capacity
    {
        release_runner_capacity(app, &capacity_lease).await;
    }
    if !recorded? {
        return per_run::not_recorded(app, &pool.id).await;
    }
    // GitHub gives a job to any runner with all the labels it asks for, so a
    // run's runner has none another run's job could ask for.
    let (labels, exclusive_labels) = match run {
        Some(run) => (vec![run.label.clone()], true),
        None => (labels, pool.exclusive_labels),
    };
    let start = AdmittedStart {
        runner_id,
        runner_name,
        provider,
        platform,
        mode: plan.mode,
        runtime: plan.runtime,
        image: plan.image,
        labels,
        exclusive_labels,
        target_repository,
        bitbucket_connection,
        gitlab_connection,
        capacity_lease,
    };
    let Some(mut claim) = tart_claim else {
        let provider = Some(start.provider.clone());
        return match start_admitted_runner(app, pool, start).await? {
            StartOutcome::Provisioned => Ok(ProvisionAttempt::Provisioned),
            StartOutcome::Deferred {
                reason,
                full_provider,
            } => Ok(ProvisionAttempt::Deferred {
                reason,
                full_provider,
                provider,
            }),
            StartOutcome::Failed(error) => {
                record_provision_failure(&app.database, pool).await?;
                Err(error)
            }
            StartOutcome::RunnerDeleted => per_run::not_recorded(app, &pool.id).await,
        };
    };
    // Its runner row is `starting` from now on, so the next pass counts it
    // and does not start another for the same need.
    claim.start(&pool.id, &start.runner_id);
    let app = app.clone();
    let pool = pool.clone();
    tokio::spawn(async move {
        let finished = match start_admitted_runner(&app, &pool, start).await {
            Ok(StartOutcome::Provisioned) => tart_lane::Finished::Provisioned,
            Ok(StartOutcome::Deferred {
                reason,
                full_provider,
            }) => tart_lane::Finished::Deferred {
                reason,
                full_provider,
            },
            Ok(StartOutcome::Failed(error)) => tart_lane::Finished::Failed {
                error,
                counts: true,
            },
            // Nothing for a pass to record. The claim wakes the next one.
            Ok(StartOutcome::RunnerDeleted) => return,
            Err(error) => tart_lane::Finished::Failed {
                error,
                counts: false,
            },
        };
        claim.finish(finished);
    });
    Ok(ProvisionAttempt::Started)
}

/// A runner start that was admitted, with its runner row recorded.
struct AdmittedStart {
    runner_id: String,
    runner_name: String,
    provider: String,
    platform: &'static str,
    mode: String,
    runtime: String,
    image: String,
    /// The pool's labels, or the one label of the run it is for (#409).
    labels: Vec<String>,
    /// It registers without the catch-all label.
    exclusive_labels: bool,
    target_repository: Option<RepositoryCapacity>,
    bitbucket_connection: Option<BitbucketPoolConnection>,
    gitlab_connection: Option<gitlab_lifecycle::GitlabConnection>,
    capacity_lease: String,
}

/// How an admitted start ended.
enum StartOutcome {
    Provisioned,
    /// Deferred, not failed (see `deferred_manager_error`); the runner is
    /// recorded as failed with its event.
    Deferred {
        reason: Option<String>,
        full_provider: Option<String>,
    },
    /// Failed, with the runner and its event recorded; it counts towards the
    /// pool's provisioning circuit, which the caller records.
    Failed(anyhow::Error),
    /// The runner was deleted meanwhile, by itself or with its pool, and what
    /// the start made is removed again (#412).
    RunnerDeleted,
}

/// Registers the admitted runner with GitHub, Bitbucket or GitLab and asks
/// the manager to start it, then records how that ended.
///
/// The runner may be deleted at any moment of that (#412). A deletion that
/// finds no container and no registration on the row removes none, so the start
/// looks whether its row is still in service after it has registered the runner
/// and after it has made the container, and undoes both if not.
async fn start_admitted_runner(
    app: &Reconciler,
    pool: &Pool,
    start: AdmittedStart,
) -> Result<StartOutcome> {
    let AdmittedStart {
        runner_id,
        runner_name,
        provider,
        platform,
        mode,
        runtime,
        image,
        labels,
        exclusive_labels,
        target_repository,
        bitbucket_connection,
        gitlab_connection,
        capacity_lease,
    } = start;
    let runner_mode = mode.as_str();
    // The GitLab runner registered for this start, deleted again if the
    // start fails after it.
    let mut gitlab_runner_id: Option<i64> = None;
    // The other two platforms' registrations, for `undo_start`.
    let mut github_registration: Option<i64> = None;
    let mut bitbucket_registration: Option<String> = None;
    // Whether the runner's row was still in service when the start ended.
    let result = async {
        let mut request = json!({
            "runnerId": runner_id,
            "poolId": pool.id,
            "name": runner_name,
            "image": image,
            "mode": runner_mode,
            "provider": provider,
            "runtime": runtime,
            "platform": platform,
            "labels": &labels,
            "cpuLimit": pool.cpu_limit,
            "memoryLimitMb": pool.memory_limit_mb,
            "network": app.config.runner_network(),
            "capacityLease": &capacity_lease,
            "pullImage": setting_bool(&app.database, "autoUpdateImages", false).await,
        });
        let (github_runner_id, bitbucket_runner_uuid) = if let Some(connection) = &bitbucket_connection {
            let access_token = runtime_secret(app, &connection.access_token_key)
                .await?
                .context("Bitbucket workspace credentials are unavailable")?;
            let runner = app
                .bitbucket
                .create_runner(
                    &BitbucketRunnerTarget::Workspace { workspace: connection.workspace.clone() },
                    &access_token,
                    &runner_name,
                    &bitbucket_runner_labels(&pool.name, &labels)?,
                )
                .await?;
            bitbucket_registration = Some(runner.uuid.clone());
            let oauth_secret = runner.oauth_client.secret.context(
                "Bitbucket did not return the one-time runner OAuth secret",
            )?;
            request["bitbucket"] = json!({
                "accountUuid": connection.workspace_uuid,
                "runnerUuid": runner.uuid,
                "oauthClientId": runner.oauth_client.id,
            });
            request["bitbucketOauthClientSecret"] = Value::String(oauth_secret);
            (None, Some(runner.uuid))
        } else if let Some(connection) = &gitlab_connection {
            let runner = gitlab_lifecycle::register(app, &pool.id, connection, &runner_id).await?;
            gitlab_runner_id = Some(i64::try_from(runner.id.get())?);
            request["gitlab"] = json!({
                "url": connection.base_url,
                "waitTimeoutSeconds": gridops_core::provisioning::GITLAB_DEFAULT_WAIT_TIMEOUT_SECS,
            });
            request["gitlabRunnerToken"] = Value::String(runner.token.expose_secret().to_owned());
            (None, None)
        } else {
            let target_installation_id = target_repository
                .as_ref()
                .map_or(pool.installation_id, |repository| repository.installation_id);
            let token = installation_token(app, target_installation_id)
                .await?
                .context("GitHub App credentials are required for autonomous reconciliation")?;
            let target = match &target_repository {
                Some(repository) => RunnerTarget::Repository {
                    owner: &repository.owner,
                    repository: &repository.name,
                },
                None => RunnerTarget::Organization {
                    organization: &pool.account_login,
                },
            };
            if pool.ephemeral {
                let jit = app
                    .github
                    .generate_jit_config(
                        target,
                        &token,
                        &JitRequest {
                            name: runner_name.clone(),
                            runner_group_id: pool.runner_group_id,
                            labels: effective_runner_labels(&provider, &labels, exclusive_labels),
                            work_folder: "_work".into(),
                        },
                    )
                    .await?;
                request["jitConfig"] = Value::String(jit.encoded_jit_config);
                (Some(jit.runner.id), None)
            } else {
                let registration = app
                    .github
                    .generate_registration_token(target, &token)
                    .await?;
                request["registrationToken"] = Value::String(registration.token);
                request["registrationUrl"] = Value::String(runner_registration_url(
                    &pool.account_login,
                    target_repository.as_ref(),
                ));
                if pool.scope == "organization" && pool.runner_group_id != 1 {
                    let group = app
                        .github
                        .runner_group_name(&pool.account_login, pool.runner_group_id, &token)
                        .await?;
                    request["runnerGroup"] = Value::String(group);
                }
                (None, None)
            }
        };
        github_registration = github_runner_id;
        if !still_wanted(&app.database, &runner_id, github_runner_id).await? {
            return Ok(false);
        }
        let created = manager_request::<CreatedRunner>(app, Method::POST, "v1/runners", Some(request)).await?;
        let updated = now_millis();
        let recorded = sqlx::query("UPDATE runners SET github_runner_id=?,bitbucket_runner_uuid=?,gitlab_runner_id=?,container_id=?,container_name=?,status=?,registered_at=?,last_heartbeat_at=?,updated_at=? WHERE id=? AND deleted_at IS NULL")
            .bind(github_runner_id)
            .bind(&bitbucket_runner_uuid)
            .bind(gitlab_runner_id)
            .bind(&created.id)
            .bind(&created.name)
            .bind(if created.state == "running" { "online" } else { "starting" })
            .bind(updated)
            .bind(updated)
            .bind(updated)
            .bind(&runner_id)
            .execute(&app.database)
            .await?;
        Result::<bool>::Ok(recorded.rows_affected() > 0)
    }
        .await;
    let deleted_start = DeletedStart {
        pool,
        runner_id: &runner_id,
        runner_name: &runner_name,
        provider: &provider,
        platform,
        repository: target_repository.as_ref(),
        github_runner_id: github_registration,
        bitbucket: bitbucket_connection
            .as_ref()
            .zip(bitbucket_registration.as_deref()),
        gitlab: gitlab_connection.as_ref().zip(gitlab_runner_id),
    };
    if matches!(result, Ok(false)) {
        if gridops_core::failure_cleanup(true, false, false).release_capacity {
            release_runner_capacity(app, &capacity_lease).await;
        }
        undo_start(app, &deleted_start).await;
        return Ok(StartOutcome::RunnerDeleted);
    }
    if let Err(error) = result {
        if gridops_core::failure_cleanup(true, false, false).release_capacity {
            release_runner_capacity(app, &capacity_lease).await;
        }
        if let (Some(connection), Some(gitlab_runner_id)) = (&gitlab_connection, gitlab_runner_id)
            && gridops_core::failure_cleanup(true, true, false).remove_provider_runner
            && let Err(cleanup_error) = gitlab_lifecycle::deregister(
                app,
                &pool.id,
                &runner_id,
                &connection.id,
                gitlab_runner_id,
            )
            .await
        {
            // The orphan sweep removes it later.
            tracing::warn!(runner_id = %runner_id, error = ?cleanup_error, "could not remove the GitLab runner of a failed start");
        }
        // Wherever the start failed: its row never names the registration, so
        // the runner's deletion could not remove it.
        if let Some((connection, runner_uuid)) = deleted_start.bitbucket
            && let Err(cleanup_error) = remove_bitbucket_runner(app, connection, runner_uuid).await
        {
            tracing::error!(runner_id = %runner_id, runner_uuid, error = ?cleanup_error, "could not remove the Bitbucket runner of a failed start; nothing tries again");
        }
        let message = error.to_string().chars().take(2_000).collect::<String>();
        let cleanup = cleanup_unrecorded_manager_runner(app, &runner_id, &provider).await;
        let manager_cleanup = match cleanup.removed {
            Ok(Some(container_id)) => json!({ "status": "removed", "containerId": container_id }),
            Ok(None) => json!({ "status": "not-found" }),
            Err(cleanup_error) => {
                tracing::warn!(runner_id = %runner_id, error = ?cleanup_error, "could not recover manager container after failed provisioning");
                json!({ "status": "failed", "error": cleanup_error.to_string().chars().take(500).collect::<String>() })
            }
        };
        let recorded = sqlx::query("UPDATE runners SET status='failed',failure_reason=?,updated_at=? WHERE id=? AND deleted_at IS NULL")
            .bind(&message)
            .bind(now_millis())
            .bind(&runner_id)
            .execute(&app.database)
            .await;
        if deleted_meanwhile(&app.database, &runner_id, recorded).await? {
            // A failed start leaves its registration to the runner's deletion,
            // and that is over.
            tracing::info!(runner_id = %runner_id, error = %message, "the start of a deleted runner failed");
            undo_start(app, &deleted_start).await;
            return Ok(StartOutcome::RunnerDeleted);
        }
        system_event(
            app,
            Some(&pool.id),
            "error",
            "Runner provisioning failed",
            &message,
            json!({ "runnerId": runner_id, "managerContainerCleanup": manager_cleanup }),
        )
        .await?;
        // A start whose connection to the agent dropped, while the agent
        // goes on answering the runner list (asked just now, by the cleanup):
        // the Mac is not away, the agent failed on this start. It counts
        // towards the circuit, or an agent that fails every start would be
        // retried every 30 s for ever. The Mac really being away (the list
        // could not ask it either) stays deferred and uncounted (#122).
        let agent_failed_the_start =
            cleanup.provider_answered && manager_error_code(&error, "tart_agent_unavailable");
        if deferred_manager_error(&error) && !agent_failed_the_start {
            return Ok(StartOutcome::Deferred {
                full_provider: host_capacity_exhausted(Some(&message)).then_some(provider),
                reason: Some(message),
            });
        }
        return Ok(StartOutcome::Failed(error));
    }
    if gitlab_connection.is_some() {
        // A GitLab start the manager accepted proves nothing about its
        // registration: the runner's exit (or busy) does, and resets then.
        set_pool_wait_reason(&app.database, &pool.id, None).await?;
    } else {
        clear_provision_failures(app, &pool.id).await?;
    }
    system_audit(
        app,
        "runner.provisioned",
        "runner",
        &runner_id,
        json!({ "poolId": pool.id, "provider": provider, "repositoryId": target_repository.as_ref().map(|repository| repository.repository_id) }),
    )
    .await?;
    Ok(StartOutcome::Provisioned)
}

/// Where a GitHub runner is registered.
fn registration_target<'a>(pool: &'a Pool, runner: &'a Runner) -> RunnerTarget<'a> {
    match (&runner.repository_owner, &runner.repository_name) {
        (Some(owner), Some(repository)) => RunnerTarget::Repository { owner, repository },
        _ => RunnerTarget::Organization {
            organization: &pool.account_login,
        },
    }
}

/// Deregisters and retires a runner. Returns `false`, leaving it in place
/// marked busy, when GitHub says it is running a job and its runtime isn't
/// known to be gone: its busy flag was missed, as happens when the
/// `in_progress` webhook arrives while the API is restarting, and removing it
/// would kill the job.
async fn delete_runner(
    app: &Reconciler,
    view: &ManagerView,
    pool: &Pool,
    runner: &Runner,
) -> Result<bool> {
    retire_runner(app, view, pool, runner, None).await
}

/// Where GitHub has `runner`.
fn registration_of<'a>(pool: &'a Pool, runner: &'a Runner) -> UnwantedRegistration<'a> {
    UnwantedRegistration {
        runner_id: &runner.id,
        runner_name: &runner.name,
        installation_id: runner.installation_id,
        owner: runner
            .repository_owner
            .as_deref()
            .unwrap_or(&pool.account_login),
        repository: runner.repository_name.as_deref(),
        github_runner_id: runner.github_runner_id,
    }
}

/// [`delete_runner`], of a runner whose registration `deregistered` GitHub has
/// removed already, if it is given: then GitHub is not asked again (#434).
async fn retire_runner(
    app: &Reconciler,
    view: &ManagerView,
    pool: &Pool,
    runner: &Runner,
    deregistered: Option<i64>,
) -> Result<bool> {
    // A Tart start running beside the pass has no VM to remove yet; removing
    // its runner now would leave the VM it is about to start without one.
    // Whatever wanted it removed asks again once the start has ended.
    if app.tart.starting(&runner.id) {
        return Ok(false);
    }
    // Its provider could not be asked this pass (the Mac sleeps): it may be
    // running a job, and its VM could not be removed anyway. It stays, and
    // whatever wanted it removed asks again once the provider answers.
    if view.out_of_sight(runner) {
        return Ok(false);
    }
    // The GitHub registration that was found and removed.
    let mut removed = deregistered;
    // What the operator is told once it is gone.
    let mut word = None;
    if runner.ci_platform == "bitbucket" {
        // A runner whose registration failed never reached Bitbucket, so there
        // is nothing to deregister. Requiring a UUID here used to fail every
        // pass and wedge the whole pool behind one failed runner.
        if let Some(runner_uuid) = bitbucket_registration(runner) {
            deregister_bitbucket_runner(app, runner, runner_uuid).await?;
        }
    } else if runner.ci_platform == "gitlab" {
        // A failed GitLab delete is logged and left to the orphan sweep: it
        // never keeps the runner in service or fails the pass (#139).
        gitlab_lifecycle::deregister_runner(app, &pool.id, runner).await;
    } else if removed.is_none() {
        let registration = registration_of(pool, runner);
        let deregistered = async {
            let token = installation_token(app, runner.installation_id)
                .await?
                .context("GitHub App credentials are unavailable")?;
            deregister_idle(&app.github, &token, &registration).await
        };
        let removals = &app.sightings.removals;
        let passes = app.sightings.both_passes();
        match removals.ask(&runner.id, passes, deregistered).await {
            Some(Ok(Deregistered::Gone(id))) => removed = id,
            Some(Ok(Deregistered::HasAJob)) if runner.status != "failed" => {
                removals.forget(&runner.id);
                tracing::info!(runner_id = %runner.id, "GitHub says the runner is running a job; keeping it");
                let now = now_millis();
                sqlx::query(
                    "UPDATE runners SET busy=1,status='busy',updated_at=? WHERE id=? AND deleted_at IS NULL",
                )
                .bind(now)
                .bind(&runner.id)
                .execute(&app.database)
                .await?;
                return Ok(false);
            }
            Some(Ok(Deregistered::HasAJob)) => {}
            unconfirmed => {
                let error = unconfirmed.and_then(Result::err);
                match removals::fate(app, pool, runner, error.as_ref()).await? {
                    removals::Fate::Stays => return Ok(false),
                    removals::Fate::Goes => {}
                    removals::Fate::GoesUnconfirmed(message) => word = Some(message),
                }
                tracing::warn!(runner_id = %runner.id, error = ?error, "could not remove GitHub runner registration");
            }
        }
    }
    // Only now: one that stays writes more.
    if runner.container_id.is_some()
        && let Err(error) = archive_runner_logs(app, pool, runner).await
    {
        tracing::warn!(runner_id = %runner.id, error = ?error, "could not archive runner logs");
    }
    if let Some(container_id) = &runner.container_id {
        remove_manager_container(app, container_id).await?;
    }
    // One whose id is known was not removed above: the next pass tries again. A
    // persistent runner registers itself, some seconds after its container
    // started: if none was found above, maybe since. Now it can't any more, so it
    // is looked for once more (#412). On a machine its container may still run;
    // `fleet::finish` does this once that is gone.
    if runner.ci_platform == "github"
        && removed.is_none()
        && (runner.github_runner_id.is_some() || runner.container_id.is_some())
    {
        remove_registration(&app.database, &registration_of(pool, runner)).await?;
    }
    let now = now_millis();
    let mut tx = app.database.begin_with("BEGIN IMMEDIATE").await?;
    // Not if a start has saved a container or a registration since `runner` was
    // read: those were not removed above (#412).
    let deleted = sqlx::query(
        "UPDATE runners SET status='deleted',busy=0,deleted_at=?,updated_at=?,
                github_runner_id=COALESCE(github_runner_id,?) WHERE id=?
           AND (deleted_at IS NOT NULL
                OR (container_id IS ? AND github_runner_id IS ? AND gitlab_runner_id IS ?))",
    )
    .bind(now)
    .bind(now)
    .bind(removed)
    .bind(&runner.id)
    .bind(&runner.container_id)
    .bind(runner.github_runner_id)
    .bind(runner.gitlab_runner_id)
    .execute(&mut *tx)
    .await?;
    if deleted.rows_affected() == 0 {
        tx.rollback().await?;
        let changed = runners(app, &pool.id)
            .await?
            .into_iter()
            .find(|row| row.id == runner.id);
        return match changed {
            Some(changed) => Box::pin(delete_runner(app, view, pool, &changed)).await,
            // Its pool was deleted, and the row with it.
            None => Ok(true),
        };
    }
    gridops_core::fleet::service::cancel_request_of_runner_in(&mut tx, &runner.id).await?;
    tx.commit().await?;
    system_audit(
        app,
        "runner.deleted",
        "runner",
        &runner.id,
        json!({ "poolId": pool.id }),
    )
    .await?;
    app.sightings.removals.forget(&runner.id);
    if let Some(message) = word {
        removals::tell(app, pool, runner, "runner.removed_unconfirmed", &message).await?;
    }
    Ok(true)
}

/// The Bitbucket registration to remove when deleting `runner`, if it ever
/// registered.
fn bitbucket_registration(runner: &Runner) -> Option<&str> {
    runner
        .bitbucket_runner_uuid
        .as_deref()
        .filter(|uuid| !uuid.is_empty())
}

async fn deregister_bitbucket_runner(
    app: &Reconciler,
    runner: &Runner,
    runner_uuid: &str,
) -> Result<()> {
    let connection_id = runner
        .bitbucket_connection_id
        .as_deref()
        .context("Bitbucket runner is missing its workspace connection")?;
    let connection = sqlx::query_as::<_, BitbucketPoolConnection>(
        "SELECT id,workspace,workspace_uuid,access_token_key FROM bitbucket_connections WHERE id=?",
    )
    .bind(connection_id)
    .fetch_optional(&app.database)
    .await?
    .context("Bitbucket workspace connection no longer exists")?;
    let access_token = runtime_secret(app, &connection.access_token_key)
        .await?
        .context("Bitbucket workspace credentials are unavailable")?;
    app.bitbucket
        .delete_runner(
            &BitbucketRunnerTarget::Workspace {
                workspace: connection.workspace,
            },
            &access_token,
            runner_uuid,
        )
        .await
}

async fn remove_manager_container(app: &Reconciler, container_id: &str) -> Result<()> {
    let token = app
        .config
        .manager_token()
        .context("GRIDOPS_MANAGER_TOKEN is required")?
        .expose_secret();
    let url = app
        .config
        .manager_url()
        .join(&format!("v1/runners/{container_id}"))?;
    let response = app.http.delete(url).bearer_auth(token).send().await?;
    let status = response.status();
    if status.is_success() || status == StatusCode::NOT_FOUND {
        return Ok(());
    }
    let detail = response.text().await.unwrap_or_default();
    bail!(
        "runner manager deletion failed ({status}): {}",
        detail.chars().take(500).collect::<String>()
    )
}

/// How the cleanup after a failed start went.
struct UnrecordedCleanup {
    /// The container or VM removed, `None` when the runner had none, or why
    /// the cleanup could not be done.
    removed: Result<Option<String>>,
    /// Whether the manager listed the runners of the runner's own provider:
    /// it could ask that provider's agent just now.
    provider_answered: bool,
}

/// After a failed start of a runner with `provider`, removes the container
/// or VM the manager may have made for it anyway.
async fn cleanup_unrecorded_manager_runner(
    app: &Reconciler,
    runner_id: &str,
    provider: &str,
) -> UnrecordedCleanup {
    let managed = match manager_request::<ManagerRunners>(
        app,
        Method::GET,
        MANAGER_RUNNER_LIST,
        None,
    )
    .await
    {
        Ok(managed) => managed,
        Err(error) => {
            return UnrecordedCleanup {
                removed: Err(error),
                provider_answered: false,
            };
        }
    };
    let own_provider_unavailable = managed
        .unavailable_providers
        .iter()
        .any(|unavailable| unavailable == provider);
    let Some(container_id) = managed
        .runners
        .into_iter()
        .find(|runner| {
            runner
                .labels
                .get("io.gridops.runner-id")
                .is_some_and(|id| id == runner_id)
        })
        .map(|runner| runner.id)
    else {
        // Not listed may only mean not asked, when the runner's own provider
        // could not be: say so rather than "not found". Another provider
        // being out of reach says nothing about this runner.
        return UnrecordedCleanup {
            removed: if own_provider_unavailable {
                Err(anyhow::anyhow!(
                    "the runner manager could not ask {provider} for this runner"
                ))
            } else {
                Ok(None)
            },
            provider_answered: !own_provider_unavailable,
        };
    };
    UnrecordedCleanup {
        removed: remove_manager_container(app, &container_id)
            .await
            .map(|()| Some(container_id)),
        provider_answered: true,
    }
}

/// What a start on the built-in host made for a runner that was deleted
/// meanwhile, as far as the start knows.
struct DeletedStart<'a> {
    pool: &'a Pool,
    runner_id: &'a str,
    runner_name: &'a str,
    provider: &'a str,
    /// GitHub, Bitbucket or GitLab.
    platform: &'a str,
    repository: Option<&'a RepositoryCapacity>,
    /// Not known for a persistent runner, which registers itself.
    github_runner_id: Option<i64>,
    bitbucket: Option<(&'a BitbucketPoolConnection, &'a str)>,
    gitlab: Option<(&'a gitlab_lifecycle::GitlabConnection, i64)>,
}

/// Removes what a start made for a runner that is deleted (#412): the
/// container first, since a persistent runner registers itself from inside it,
/// then the registration. What can't be removed is logged. GitHub's
/// registration is left to [`retry_github_runner_cleanup`], which tries until it
/// is gone, and removed here only if that can't be noted; GitLab's is left to the
/// orphan sweep. A container that stayed goes with the retry too, or exits once
/// its runner's registration is gone, and [`cleanup_orphaned_manager_containers`]
/// takes it then. Nothing tries again for Bitbucket.
async fn undo_start(app: &Reconciler, start: &DeletedStart<'_>) {
    let runner_id = start.runner_id;
    tracing::info!(runner_id, "undoing the start of a runner deleted meanwhile");
    if let Err(error) = cleanup_unrecorded_manager_runner(app, runner_id, start.provider)
        .await
        .removed
    {
        tracing::error!(runner_id, error = ?error, "could not remove the container of a runner deleted during its start; it goes with its registration, or once it has exited");
    }
    let removed = if let Some((connection, gitlab_runner_id)) = start.gitlab {
        let pool_id = &start.pool.id;
        gitlab_lifecycle::deregister(app, pool_id, runner_id, &connection.id, gitlab_runner_id)
            .await
    } else if let Some((connection, runner_uuid)) = start.bitbucket {
        remove_bitbucket_runner(app, connection, runner_uuid).await
    } else if start.platform == "github" {
        let registration = UnwantedRegistration {
            runner_id,
            runner_name: start.runner_name,
            installation_id: start
                .repository
                .map_or(start.pool.installation_id, |repository| {
                    repository.installation_id
                }),
            owner: start
                .repository
                .map_or(&start.pool.account_login, |repository| &repository.owner),
            repository: start.repository.map(|repository| &*repository.name),
            github_runner_id: start.github_runner_id,
        };
        match remove_registration(&app.database, &registration).await {
            Ok(()) => Ok(()),
            // Nothing else knows of it.
            Err(error) => {
                tracing::warn!(runner_id, error = ?error, "could not note a GitHub registration to remove; removing it now");
                remove_from_github(app, &registration).await.map(drop)
            }
        }
    } else {
        // It was never registered.
        Ok(())
    };
    if let Err(error) = removed {
        tracing::error!(runner_id, platform = start.platform, error = ?error, "could not remove the registration of a runner deleted during its start");
    }
}

/// Removes the registration from GitHub now; answers its id if there was one.
async fn remove_from_github(
    app: &Reconciler,
    registration: &UnwantedRegistration<'_>,
) -> Result<Option<i64>> {
    let removal = async {
        let token = installation_token(app, registration.installation_id)
            .await?
            .context("GitHub App credentials are unavailable")?;
        remove_registration_now(&app.github, &token, registration).await
    };
    tokio::time::timeout(removals::ONE_REMOVAL, removal)
        .await
        .unwrap_or_else(|_| Err(anyhow::anyhow!("GitHub gave no answer in time")))
}

/// Removes what the manager still has for a runner whose registration is looked
/// for by name, unless the runner is in service: as long as its container runs,
/// it may still register itself (#412). The container of a runner that had a
/// placement is its machine's, and the manager knows nothing of it.
async fn remove_leftover_container(app: &Reconciler, runner_id: &str) -> Result<()> {
    let row: Option<(String, bool)> = sqlx::query_as(
        "SELECT provider,deleted_at IS NULL
                OR EXISTS (SELECT 1 FROM workload_placements WHERE workload_id=runners.id)
           FROM runners WHERE id=?",
    )
    .bind(runner_id)
    .fetch_optional(&app.database)
    .await?;
    // Of a runner whose pool is gone too, neither is known: the manager is asked,
    // and if it can't ask one of its providers now, the container counts as gone.
    let provider = match row {
        Some((_, true)) => return Ok(()),
        Some((provider, false)) => provider,
        None => String::new(),
    };
    cleanup_unrecorded_manager_runner(app, runner_id, &provider)
        .await
        .removed
        .map(drop)
}

async fn remove_bitbucket_runner(
    app: &Reconciler,
    connection: &BitbucketPoolConnection,
    runner_uuid: &str,
) -> Result<()> {
    let access_token = runtime_secret(app, &connection.access_token_key)
        .await?
        .context("Bitbucket workspace credentials are unavailable")?;
    let target = BitbucketRunnerTarget::Workspace {
        workspace: connection.workspace.clone(),
    };
    app.bitbucket
        .delete_runner(&target, &access_token, runner_uuid)
        .await
}

/// Every runner that is not deleted.
const LIVE_RUNNER_IDS: &str = "SELECT id FROM runners WHERE deleted_at IS NULL";

async fn cleanup_orphaned_manager_containers(
    app: &Reconciler,
    managed: &[ManagedRunner],
) -> Result<()> {
    let live_runner_ids = sqlx::query_scalar::<_, String>(LIVE_RUNNER_IDS)
        .fetch_all(&app.database)
        .await?
        .into_iter()
        .collect::<HashSet<_>>();
    for runner in orphaned_manager_containers(managed, &live_runner_ids) {
        let Some(runner_id) = runner.labels.get("io.gridops.runner-id") else {
            continue;
        };
        let pool_id = runner.labels.get("io.gridops.pool-id").map(String::as_str);
        match remove_manager_container(app, &runner.id).await {
            Ok(()) => {
                tracing::info!(container_id = %runner.id, runner_id, "removed orphaned runner container");
                system_event(
                    app,
                    pool_id,
                    "warning",
                    "Orphaned runner container removed",
                    "GridOps removed an unreferenced stopped runner container before it could consume host capacity.",
                    json!({ "runnerId": runner_id, "containerId": runner.id, "state": runner.state }),
                )
                .await?;
            }
            Err(error) => {
                tracing::warn!(container_id = %runner.id, runner_id, error = ?error, "could not remove orphaned runner container");
            }
        }
    }
    Ok(())
}

fn orphaned_manager_containers<'a>(
    managed: &'a [ManagedRunner],
    live_runner_ids: &HashSet<String>,
) -> Vec<&'a ManagedRunner> {
    managed
        .iter()
        .filter(|runner| {
            matches!(runner.state.as_str(), "created" | "exited" | "dead")
                && runner
                    .labels
                    .get("io.gridops.managed")
                    .is_some_and(|managed| managed == "true")
                && runner
                    .labels
                    .get("io.gridops.runner-id")
                    .is_some_and(|runner_id| !live_runner_ids.contains(runner_id))
        })
        .collect()
}

/// The pool's runners that are not deleted, newest first. Binds the pool.
const POOL_RUNNERS: &str = r#"SELECT runner.id,COALESCE(repo.installation_id,pool.installation_id) AS installation_id,
           runner.name,runner.container_id,runner.github_runner_id,runner.ci_platform,
           runner.bitbucket_connection_id,runner.bitbucket_runner_uuid,
           runner.gitlab_connection_id,runner.gitlab_runner_id,
           runner.target_repository_id,runner.target_run_id,repo.owner AS repository_owner,repo.name AS repository_name,
           runner.provider,runner.status,runner.busy,runner.last_job_id,runner.configuration_version,runner.updated_at,
           EXISTS(SELECT 1 FROM workload_intents intent WHERE intent.workload_id=runner.id) AS fleet
           FROM runners runner JOIN runner_pools pool ON pool.id=runner.pool_id
           LEFT JOIN repositories repo ON repo.id=runner.target_repository_id
           WHERE runner.pool_id=? AND runner.deleted_at IS NULL ORDER BY runner.created_at DESC"#;

async fn runners(app: &Reconciler, pool_id: &str) -> Result<Vec<Runner>> {
    Ok(sqlx::query_as::<_, Runner>(POOL_RUNNERS)
        .bind(pool_id)
        .fetch_all(&app.database)
        .await?)
}

/// How long the fleet health rollups and snapshots are kept (#197).
const FLEET_HEALTH_RETENTION_DAYS: i64 = 90;
/// How long a processed webhook delivery's row is kept (#343): the old
/// default of `webhookRetentionDays`, which now governs only its payload. A
/// delivery that is not processed is never deleted.
const WEBHOOK_ROW_RETENTION_DAYS: i64 = 90;

/// Fleet output whose runner ended without the agent closing its stream (it
/// restarted, or lost the session) still counts against the budget. It runs on
/// every pass under the write lock, so it starts from the few open streams, not
/// from the placement history. Binds the time before which a stream was last
/// written.
const CLOSE_ABANDONED_OUTPUT: &str =
    "UPDATE log_streams INDEXED BY log_streams_incomplete_idx SET complete=1
      WHERE complete=0 AND updated_at < ?
        AND EXISTS (SELECT 1 FROM fleet_output_streams o
          CROSS JOIN workload_placements p ON p.id=o.placement_id
          WHERE o.log_stream_id=log_streams.id AND p.state IN ('stopped','cleaned','failed'))";

async fn cleanup_retention(app: &Reconciler) -> Result<()> {
    let now = now_millis();
    let webhook_cutoff = now - WEBHOOK_ROW_RETENTION_DAYS * 86_400_000;
    let audit_cutoff =
        now - setting_i64(&app.database, "auditRetentionDays", 365).await * 86_400_000;
    let capacity_cutoff = now - 31 * 86_400_000;
    let fleet_health_cutoff = now - FLEET_HEALTH_RETENTION_DAYS * 86_400_000;
    let expired_logs =
        sqlx::query("SELECT path FROM log_streams WHERE expires_at IS NOT NULL AND expires_at < ?")
            .bind(now)
            .fetch_all(&app.database)
            .await?;
    for row in expired_logs {
        let filename = row.get::<String, _>("path");
        if let Some(path) = safe_log_path(app, &filename) {
            match tokio::fs::remove_file(path).await {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    tracing::warn!(filename, error = ?error, "could not remove expired log file");
                }
            }
        }
    }
    sqlx::query("DELETE FROM log_streams WHERE expires_at IS NOT NULL AND expires_at < ?")
        .bind(now)
        .execute(&app.database)
        .await?;
    sqlx::query(CLOSE_ABANDONED_OUTPUT)
        .bind(now - 3_600_000)
        .execute(&app.database)
        .await?;
    enforce_log_storage_budget(app).await?;
    for table in RetentionTable::ALL {
        let cutoff = match table {
            RetentionTable::WebhookDeliveries => webhook_cutoff,
            RetentionTable::AuditEvents => audit_cutoff,
            // 31 days. Machine samples back the overview's workload chart,
            // which shows up to 30 days.
            RetentionTable::CapacitySamples
            | RetentionTable::HostSamples
            | RetentionTable::ReconcilerPasses => capacity_cutoff,
            // Fleet health keeps 90 days (#197): the hourly rollups and the
            // score snapshots, each deleted through its time index.
            RetentionTable::FleetHealthHourly
            | RetentionTable::FleetHostHourly
            | RetentionTable::FleetHealthSnapshots => fleet_health_cutoff,
        };
        prune_retained_table(app, table, cutoff).await;
    }
    clear_webhook_payloads(app, now).await;
    prune_inventory_snapshots(app, now).await;
    Ok(())
}

/// Clears the payloads of processed webhook deliveries older than
/// `webhookRetentionDays` (#343) in bounded batches, keeping their rows. It
/// waits for the API's webhook sweep (#342) to have recorded a pass, so the
/// deliveries left unprocessed before the sweep was deployed are processed
/// first (no unprocessed payload is ever cleared anyway). A failure is logged
/// and does not fail the pass: what is left goes on the next pass, as does
/// anything past the per-pass cap.
async fn clear_webhook_payloads(app: &Reconciler, now: i64) {
    match setting_exists(&app.database, retention::WEBHOOK_SWEEP_MARKER_KEY).await {
        Ok(true) => {}
        Ok(false) => return,
        Err(error) => {
            tracing::warn!(error = ?error, "could not read the webhook sweep marker");
            return;
        }
    }
    let days = setting_i64(
        &app.database,
        retention::WEBHOOK_RETENTION_DAYS_KEY,
        retention::DEFAULT_WEBHOOK_RETENTION_DAYS,
    )
    .await;
    match retention::clear_webhook_payloads(
        &app.database,
        now - days * 86_400_000,
        retention::BATCH_SIZE,
        retention::MAX_BATCHES,
    )
    .await
    {
        Ok(0) => {}
        Ok(cleared) => tracing::info!(cleared, "cleared old webhook payloads"),
        Err(error) => tracing::warn!(error = ?error, "could not clear old webhook payloads"),
    }
}

/// Deletes the rows of one retained table older than `cutoff` in bounded
/// batches (#222), so the pass never holds the write lock for long. A failure
/// is logged and does not fail the pass or stop the other tables' prunes:
/// what is left goes on the next pass, as does anything past the per-pass cap.
async fn prune_retained_table(app: &Reconciler, table: RetentionTable, cutoff: i64) {
    match retention::prune(
        &app.database,
        table,
        cutoff,
        retention::BATCH_SIZE,
        retention::MAX_BATCHES,
    )
    .await
    {
        Ok(0) => {}
        Ok(deleted) => tracing::info!(table = table.as_str(), deleted, "pruned old rows"),
        Err(error) => {
            tracing::warn!(table = table.as_str(), error = ?error, "could not prune old rows");
        }
    }
}

/// Deletes old fleet inventory snapshots in bounded batches (#152), keeping
/// `inventorySnapshotRetentionDays` of them and every open session's current
/// one. A failure is logged and does not fail the pass: what is left goes on
/// the next pass, as does anything past the per-pass cap.
async fn prune_inventory_snapshots(app: &Reconciler, now: i64) {
    use gridops_core::fleet::registry::snapshot_retention as snapshots;
    let days = setting_i64(
        &app.database,
        snapshots::RETENTION_DAYS_KEY,
        snapshots::DEFAULT_RETENTION_DAYS,
    )
    .await;
    match snapshots::prune_inventory_snapshots(
        &app.database,
        snapshots::cutoff_millis(now, days),
        snapshots::BATCH_SIZE,
        snapshots::MAX_BATCHES,
    )
    .await
    {
        Ok(0) => {}
        Ok(deleted) => tracing::info!(deleted, "pruned old fleet inventory snapshots"),
        Err(error) => {
            tracing::warn!(error = ?error, "could not prune old fleet inventory snapshots");
        }
    }
}

/// Deletes the agent log lines older than a day, including those of machines
/// that went quiet, in bounded batches (#402). A failure is logged and does
/// not fail the pass: what is left goes on the next pass, as does anything
/// past the per-pass cap.
async fn prune_agent_logs(app: &Reconciler) {
    use gridops_core::fleet::registry::logs;
    match logs::prune_agent_logs(
        &app.database,
        now_millis() - logs::AGENT_LOG_RETENTION_MILLIS,
        retention::BATCH_SIZE,
        retention::MAX_BATCHES,
    )
    .await
    {
        Ok(0) => {}
        Ok(deleted) => tracing::info!(deleted, "pruned old agent log lines"),
        Err(error) => tracing::warn!(error = ?error, "could not prune old agent log lines"),
    }
}

async fn enforce_log_storage_budget(app: &Reconciler) -> Result<()> {
    let budget_bytes = setting_i64(&app.database, "logStorageBudgetMb", 4_096)
        .await
        .clamp(100, 1_048_576)
        .saturating_mul(1_024 * 1_024);
    let mut retained_bytes = sqlx::query_scalar::<_, i64>(
        "SELECT COALESCE(SUM(size_bytes),0) FROM log_streams WHERE complete=1",
    )
    .fetch_one(&app.database)
    .await?;
    if retained_bytes <= budget_bytes {
        return Ok(());
    }
    let logs = sqlx::query(
        "SELECT id,path,size_bytes FROM log_streams WHERE complete=1 ORDER BY created_at,id",
    )
    .fetch_all(&app.database)
    .await?;
    for row in logs {
        if retained_bytes <= budget_bytes {
            break;
        }
        let id = row.get::<String, _>("id");
        let filename = row.get::<String, _>("path");
        let size_bytes = row.get::<i64, _>("size_bytes").max(0);
        let Some(path) = safe_log_path(app, &filename) else {
            tracing::warn!(
                id,
                filename,
                "refusing to remove an invalid retained-log path"
            );
            continue;
        };
        match tokio::fs::remove_file(path).await {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                tracing::warn!(id, filename, error = ?error, "could not remove retained log while enforcing storage budget");
                continue;
            }
        }
        sqlx::query("DELETE FROM log_streams WHERE id=?")
            .bind(&id)
            .execute(&app.database)
            .await?;
        retained_bytes = retained_bytes.saturating_sub(size_bytes);
    }
    Ok(())
}

async fn archive_runner_logs(app: &Reconciler, pool: &Pool, runner: &Runner) -> Result<()> {
    let Some(container_id) = runner.container_id.as_deref() else {
        return Ok(());
    };
    if sqlx::query_scalar::<_, String>(
        "SELECT id FROM log_streams WHERE runner_id=? AND source=? AND complete=1 ORDER BY created_at DESC LIMIT 1",
    )
    .bind(&runner.id)
    .bind(&runner.provider)
    .fetch_optional(&app.database)
    .await?
    .is_some()
    {
        return Ok(());
    }
    let token = app
        .config
        .manager_token()
        .context("GRIDOPS_MANAGER_TOKEN is required")?
        .expose_secret();
    let url = app
        .config
        .manager_url()
        .join(&format!("v1/runners/{container_id}/logs?tail=100000"))?;
    let response = app.http.get(url).bearer_auth(token).send().await?;
    let status = response.status();
    if !status.is_success() {
        let detail = response.text().await.unwrap_or_default();
        bail!(
            "runner log download failed ({status}): {}",
            detail.chars().take(300).collect::<String>()
        );
    }

    tokio::fs::create_dir_all(app.config.log_directory()).await?;
    let stream_id = uuid::Uuid::new_v4().to_string();
    let filename = format!("{stream_id}.log");
    let path = safe_log_path(app, &filename).context("generated log path is invalid")?;
    let write_result = async {
        let mut file = tokio::fs::File::create(&path).await?;
        let mut stream = response.bytes_stream();
        let mut checksum = Sha256::new();
        let mut size_bytes = 0_i64;
        while let Some(chunk) = stream.next().await {
            let chunk = chunk?;
            let remaining = usize::try_from(MAX_ARCHIVED_LOG_BYTES - size_bytes).unwrap_or(0);
            if remaining == 0 {
                break;
            }
            let retained = &chunk[..chunk.len().min(remaining)];
            checksum.update(retained);
            size_bytes =
                size_bytes.saturating_add(i64::try_from(retained.len()).unwrap_or(i64::MAX));
            file.write_all(retained).await?;
        }
        file.flush().await?;
        Result::<(i64, String)>::Ok((size_bytes, hex::encode(checksum.finalize())))
    }
    .await;
    let (size_bytes, checksum) = match write_result {
        Ok(result) => result,
        Err(error) => {
            let _ = tokio::fs::remove_file(&path).await;
            return Err(error);
        }
    };
    let now = now_millis();
    let retention_days = setting_i64(&app.database, "logRetentionDays", 30).await;
    let repository = runner
        .repository_owner
        .as_ref()
        .zip(runner.repository_name.as_ref())
        .map(|(owner, repository)| format!("{owner}/{repository}"));
    let inserted = sqlx::query(
        r#"INSERT INTO log_streams (
          id,runner_id,job_id,installation_id,runner_name,pool_name,repository,source,path,
          size_bytes,complete,checksum,expires_at,created_at,updated_at
        ) VALUES (?,?,?,?,?,?,?,?,?, ?,1,?,?,?,?)"#,
    )
    .bind(&stream_id)
    .bind(&runner.id)
    .bind(runner.last_job_id)
    .bind(runner.installation_id)
    .bind(&runner.name)
    .bind(&pool.name)
    .bind(repository)
    .bind(&runner.provider)
    .bind(&filename)
    .bind(size_bytes)
    .bind(checksum)
    .bind(now + retention_days * 86_400_000)
    .bind(now)
    .bind(now)
    .execute(&app.database)
    .await;
    if let Err(error) = inserted {
        let _ = tokio::fs::remove_file(&path).await;
        return Err(error.into());
    }
    Ok(())
}

fn safe_log_path(app: &Reconciler, filename: &str) -> Option<std::path::PathBuf> {
    let candidate = std::path::Path::new(filename);
    if candidate.is_absolute()
        || candidate.components().count() != 1
        || candidate.file_name().and_then(|value| value.to_str()) != Some(filename)
        || filename.len() > 128
        || !filename
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    {
        return None;
    }
    Some(app.config.log_directory().join(filename))
}

async fn manager_request<T: serde::de::DeserializeOwned>(
    app: &Reconciler,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> Result<T> {
    let token = app
        .config
        .manager_token()
        .context("GRIDOPS_MANAGER_TOKEN is required")?
        .expose_secret();
    let url = app
        .config
        .manager_url()
        .join(path.trim_start_matches('/'))?;
    let mut request = app.http.request(method, url).bearer_auth(token);
    if let Some(body) = body {
        request = request.json(&body);
    }
    let response = request.send().await?;
    let status = response.status();
    let text = response.text().await?;
    if !status.is_success() {
        if status == StatusCode::NOT_FOUND {
            bail!("runner manager object was not found");
        }
        bail!(manager_failure(status, &text));
    }
    // A 204 (a removed sandbox or a released lease) has no body; callers that
    // ignore the result read it as null.
    if text.trim().is_empty() {
        return Ok(serde_json::from_value(Value::Null)?);
    }
    Ok(serde_json::from_str(&text)?)
}

/// The reason a request that the manager could not pass on to the Tart agent
/// is recorded with (`tart_agent_unavailable`), whatever the manager said,
/// unless it names the time limit the agent missed (`missed_time_limit`). It
/// reaches runner failure reasons, pool reasons and events, which the API
/// serves to anyone who may read the pool, and a manager from before round 3
/// of #122 says which URL it could not reach, so its words go to the log only.
const TART_AGENT_UNAVAILABLE_REASON: &str =
    "Tart agent is unavailable: it could not be reached or stopped answering.";

/// What is said of a Tart agent that did not answer within the manager's time
/// limit, from the `timeLimitSeconds` the manager sent. `None` for anything
/// but a whole number: the agent failed otherwise, or the manager is from
/// before #483. Nothing else is passed on, as it could name the agent's URL.
fn missed_time_limit(time_limit_seconds: &Value) -> Option<String> {
    time_limit_seconds
        .as_u64()
        .map(|seconds| format!("did not answer within {seconds} seconds"))
}

/// What a failed manager request is recorded as: its status, the manager's
/// error code and its reason, which is never left empty.
fn manager_failure(status: StatusCode, text: &str) -> String {
    let payload = serde_json::from_str::<Value>(text).ok();
    let code = payload
        .as_ref()
        .and_then(|value| value.get("code"))
        .and_then(Value::as_str)
        .unwrap_or("manager_error");
    let message = payload
        .as_ref()
        .and_then(|value| value.get("error"))
        .and_then(Value::as_str)
        .unwrap_or(text)
        .trim();
    let message = if code == "tart_agent_unavailable" {
        tracing::info!(%status, detail = %message, "the runner manager could not reach the Tart agent");
        payload
            .as_ref()
            .and_then(|value| value.get("timeLimitSeconds"))
            .and_then(missed_time_limit)
            .map_or_else(
                || TART_AGENT_UNAVAILABLE_REASON.to_owned(),
                |missed| format!("Tart agent is unavailable: it {missed}."),
            )
    } else if message.is_empty() {
        "the runner manager answered without saying why".to_owned()
    } else {
        message.to_owned()
    };
    format!(
        "runner manager request failed ({status}) [{code}]: {}",
        message.chars().take(500).collect::<String>()
    )
}

struct CapacityAdmission {
    lease_id: Option<String>,
    reason: Option<String>,
}

async fn reserve_runner_capacity(
    app: &Reconciler,
    runner_id: &str,
    pool_id: &str,
    provider: &str,
    runtime: &str,
    cpu_limit: f64,
    memory_limit_mb: i64,
) -> Result<CapacityAdmission> {
    let response = manager_request::<Value>(
        app,
        Method::POST,
        "v1/admissions",
        Some(json!({
            "runnerId": runner_id,
            "poolId": pool_id,
            "provider": provider,
            "runtime": runtime,
            "cpuLimit": cpu_limit,
            "memoryLimitMb": memory_limit_mb,
            "reconcilePass": app.pass.load(Ordering::Relaxed),
        })),
    )
    .await;
    match response {
        Ok(value) => Ok(CapacityAdmission {
            lease_id: value
                .get("leaseId")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned),
            reason: None,
        }),
        Err(error) if deferred_manager_error(&error) => Ok(CapacityAdmission {
            lease_id: None,
            reason: Some(error.to_string()),
        }),
        Err(error) => Err(error),
    }
}

async fn release_runner_capacity(app: &Reconciler, lease_id: &str) {
    if let Err(error) = manager_request::<Value>(
        app,
        Method::DELETE,
        &format!("v1/admissions/{lease_id}"),
        None,
    )
    .await
    {
        tracing::warn!(lease_id, error = ?error, "could not release runner capacity reservation");
    }
}

/// Manager refusals that mean "not now" rather than a fault: the pool waits
/// and they never count towards its provisioning circuit. Lacking a macOS VM
/// slot is one, whether admission refused the start (`vm_slot_busy`) or the
/// Tart agent's safety-net wait ran out (`vm_slot_unavailable`, #95).
fn deferred_manager_error(error: &anyhow::Error) -> bool {
    let message = error.to_string();
    [
        "[host_capacity_exhausted]",
        "[host_disk_guardrail]",
        "[provisioning_paused]",
        "[vm_slot_busy]",
        "[vm_slot_unavailable]",
        // The Mac went to sleep, or its agent stopped, during the admission
        // or the start: the Mac is away, the pool's start is not broken
        // (#122). Counting it opened the pool's circuit after a few nights.
        "[tart_agent_unavailable]",
    ]
    .iter()
    .any(|code| message.contains(code))
}

/// Whether the manager refused the request with error `code`.
fn manager_error_code(error: &anyhow::Error, code: &str) -> bool {
    error.to_string().contains(&format!("[{code}]"))
}

fn host_capacity_exhausted(reason: Option<&str>) -> bool {
    reason.is_some_and(|reason| reason.contains("[host_capacity_exhausted]"))
}

/// A deferred start's reason without the transport prefix and error code.
fn reason_message(reason: &str) -> &str {
    reason
        .split_once("]: ")
        .map_or(reason, |(_, message)| message)
}

/// What the event of a pool that begins to wait says: that the host is full,
/// unless its agent could not be asked at all, which says nothing about its
/// capacity (#483).
fn wait_message(reason: Option<&str>) -> String {
    match reason {
        Some(reason)
            if reason.contains("[tart_agent_unavailable]")
                || reason.contains("[provider_unavailable]") =>
        {
            format!("{} GridOps will ask again.", reason_message(reason))
        }
        _ => "The runner host has no safe capacity available; GridOps will retry without exceeding host limits.".to_owned(),
    }
}

/// How a pool waits when its next runner was deferred.
#[derive(Debug, PartialEq, Eq)]
struct PoolWait {
    /// When to ask again; `None` asks on the very next pass.
    retry_after_ms: Option<i64>,
    /// The manager's reason, without the transport prefix, for the pool page.
    reason: Option<String>,
}

/// Whether a deferred start waits in the manager's line for the Mac: refused
/// for lack of one of its VM slots, or of room in `GridOps`'s own budget there
/// (`full_provider` is `tart`).
fn in_tart_line(reason: Option<&str>, full_provider: Option<&str>) -> bool {
    reason.is_some_and(|reason| reason.contains("[vm_slot_busy]"))
        || (full_provider == Some("tart") && host_capacity_exhausted(reason))
}

/// Tells the Tart lane a pool waits in the Mac's line, so the slots are
/// watched and the pass woken when one frees.
fn note_line_wait(app: &Reconciler, reason: Option<&str>, full_provider: Option<&str>) {
    if in_tart_line(reason, full_provider) {
        app.tart.note_line_wait();
    }
}

/// A start waiting in the Mac's line (`in_tart_line`) asks again on the next
/// pass, so the pool keeps its place in the manager's line for the Mac (a
/// pool that misses a whole round leaves it). Other waits pause half a
/// minute.
fn pool_wait(reason: Option<&str>, full_provider: Option<&str>) -> PoolWait {
    let retry_after_ms = if in_tart_line(reason, full_provider) {
        None
    } else {
        Some(30_000)
    };
    PoolWait {
        retry_after_ms,
        reason: reason.map(|reason| reason_message(reason).chars().take(2_000).collect()),
    }
}

/// A start that was refused or deferred, as the pass records it.
struct Refusal {
    reason: Option<String>,
    full_provider: Option<String>,
}

impl Refusal {
    /// Keeps the one to record of several in a pass: the first, unless a later
    /// one waits in the Mac's line. That one asks again on the next pass, and
    /// would lose its place in the line if the pool paused for the other.
    fn note(self, noted: &mut Option<Self>) {
        let in_line = |refusal: &Self| {
            in_tart_line(refusal.reason.as_deref(), refusal.full_provider.as_deref())
        };
        if noted
            .as_ref()
            .is_none_or(|noted| in_line(&self) && !in_line(noted))
        {
            *noted = Some(self);
        }
    }
}

/// Records that the pool waits for the host, and pauses it as [`pool_wait`] says.
async fn defer_pool_capacity(
    database: &SqlitePool,
    pool: &Pool,
    reason: Option<&str>,
    full_provider: Option<&str>,
) -> Result<()> {
    record_pool_wait(database, pool, reason, &pool_wait(reason, full_provider)).await
}

/// Records that the pool waits, and tells of it once: on the pass it began.
async fn record_pool_wait(
    database: &SqlitePool,
    pool: &Pool,
    reason: Option<&str>,
    wait: &PoolWait,
) -> Result<()> {
    let retry_at = wait
        .retry_after_ms
        .map(|delay| now_millis().saturating_add(delay));
    sqlx::query(
        "UPDATE runner_pools SET state='waiting',provision_retry_at=?,updated_at=? WHERE id=? AND state!='deleting'",
    )
    .bind(retry_at)
    .bind(now_millis())
    .bind(&pool.id)
    .execute(database)
    .await?;
    set_pool_wait_reason(database, &pool.id, wait.reason.as_deref()).await?;
    tell_pool_waits(database, pool, reason, retry_at).await
}

/// Writes the event of a pool that waits, on the pass it began.
async fn tell_pool_waits(
    database: &SqlitePool,
    pool: &Pool,
    reason: Option<&str>,
    retry_at: Option<i64>,
) -> Result<()> {
    if pool.state != "waiting" {
        let mut metadata = json!({ "retryAt": retry_at });
        if let Some(reason) = reason {
            metadata["reason"] = Value::String(reason.chars().take(2_000).collect());
        }
        pool_event(
            database,
            Some(&pool.id),
            "warning",
            "Runner provisioning waiting",
            &wait_message(reason),
            metadata,
        )
        .await?;
    }
    Ok(())
}

/// Records why the pool waits, or clears it with `None`.
async fn set_pool_wait_reason(
    database: &SqlitePool,
    pool_id: &str,
    reason: Option<&str>,
) -> Result<()> {
    match reason {
        Some(reason) => {
            sqlx::query(
                "INSERT INTO runner_pool_waits (pool_id,reason,updated_at) VALUES (?,?,?)
                 ON CONFLICT(pool_id) DO UPDATE SET reason=excluded.reason,updated_at=excluded.updated_at",
            )
            .bind(pool_id)
            .bind(reason)
            .bind(now_millis())
            .execute(database)
            .await?;
        }
        None => {
            sqlx::query("DELETE FROM runner_pool_waits WHERE pool_id=?")
                .bind(pool_id)
                .execute(database)
                .await?;
        }
    }
    Ok(())
}

/// Ends the pool's provisioning failures: its count, pause and circuit, and
/// any wait. A start that proved the pool can provision calls it: a GitHub or
/// Bitbucket start the manager accepted, or a GitLab runner that proved its
/// registration (#139).
async fn clear_provision_failures(app: &Reconciler, pool_id: &str) -> Result<()> {
    sqlx::query(
        "UPDATE runner_pools SET provision_failure_count=0,provision_retry_at=NULL,provision_circuit_open=0 WHERE id=?",
    )
    .bind(pool_id)
    .execute(&app.database)
    .await?;
    set_pool_wait_reason(&app.database, pool_id, None).await
}

async fn record_provision_failure(database: &SqlitePool, pool: &Pool) -> Result<()> {
    let attempts = pool.provision_failure_count.saturating_add(1);
    let (circuit_open, delay_ms) = provision_failure_policy(attempts);
    let retry_at = now_millis().saturating_add(delay_ms);
    sqlx::query(
        "UPDATE runner_pools SET provision_failure_count=?,provision_retry_at=?,provision_circuit_open=?,state=?,updated_at=? WHERE id=? AND state!='deleting'",
    )
    .bind(attempts)
    .bind(retry_at)
    .bind(circuit_open)
    .bind(if circuit_open { "blocked" } else { "backoff" })
    .bind(now_millis())
    .bind(&pool.id)
    .execute(database)
    .await?;
    // A start that failed ends any wait before it: the pause now is the
    // failure's, and the pool is shown backing off or blocked.
    set_pool_wait_reason(database, &pool.id, None).await?;
    if circuit_open && !pool.provision_circuit_open {
        pool_event(
            database,
            Some(&pool.id),
            "error",
            "Provisioning circuit opened",
            "GridOps paused provisioning for this pool after three consecutive failures and retries automatically every 15 minutes. Retry the pool to try sooner.",
            json!({ "attempts": attempts, "retryAt": retry_at }),
        )
        .await?;
    }
    Ok(())
}

const PROVISION_CIRCUIT_COOLDOWN_MS: i64 = 15 * 60 * 1_000;

/// Whether the pool's circuit is open after `attempts` consecutive failures,
/// and how long to wait before the next attempt.
fn provision_failure_policy(attempts: i64) -> (bool, i64) {
    if attempts >= 3 {
        (true, PROVISION_CIRCUIT_COOLDOWN_MS)
    } else {
        (false, provision_backoff_ms(attempts))
    }
}

fn provision_backoff_ms(attempts: i64) -> i64 {
    let exponent = u32::try_from(attempts.saturating_sub(1).clamp(0, 10)).unwrap_or(10);
    30_000_i64.saturating_mul(2_i64.saturating_pow(exponent))
}

async fn setting_i64(database: &SqlitePool, key: &str, fallback: i64) -> i64 {
    sqlx::query("SELECT value FROM settings WHERE key=?")
        .bind(key)
        .fetch_optional(database)
        .await
        .ok()
        .flatten()
        .and_then(|row| serde_json::from_str::<i64>(row.get::<&str, _>("value")).ok())
        .unwrap_or(fallback)
}

/// Whether `settings` holds a row for `key`, whatever its value.
async fn setting_exists(database: &SqlitePool, key: &str) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar::<_, i64>("SELECT 1 FROM settings WHERE key=?")
        .bind(key)
        .fetch_optional(database)
        .await
        .map(|row| row.is_some())
}

async fn setting_bool(database: &SqlitePool, key: &str, fallback: bool) -> bool {
    sqlx::query_scalar::<_, String>("SELECT value FROM settings WHERE key=?")
        .bind(key)
        .fetch_optional(database)
        .await
        .ok()
        .flatten()
        .and_then(|value| serde_json::from_str::<bool>(&value).ok())
        .unwrap_or(fallback)
}

fn runner_registration_url(
    account_login: &str,
    repository: Option<&gridops_core::RepositoryCapacity>,
) -> String {
    match repository {
        Some(repository) => format!(
            "https://github.com/{}/{}",
            repository.owner, repository.name
        ),
        None => format!("https://github.com/{account_login}"),
    }
}

async fn installation_token(app: &Reconciler, installation_id: i64) -> Result<Option<String>> {
    let Some((app_id, private_key)) = app_credentials(app).await? else {
        return Ok(None);
    };
    app.github
        .installation_token_with_credentials(installation_id, &app_id, &private_key)
        .await
        .map(Some)
}

/// The `GridOps` App's id and private key (PEM): each its runtime secret,
/// else `Config`'s. `None` when either is missing.
async fn app_credentials(app: &Reconciler) -> Result<Option<(String, String)>> {
    let app_id = match runtime_secret(app, "github.app_id").await? {
        Some(value) => Some(value),
        None => app.config.github_app_id().map(ToOwned::to_owned),
    };
    let private_key = match runtime_secret(app, "github.app_private_key").await? {
        Some(value) => Some(value),
        None => app
            .config
            .github_app_private_key()
            .map(|value| value.expose_secret().to_owned()),
    };
    Ok(app_id.zip(private_key))
}

/// The credentials GitLab connection `connection_id` calls GitLab with: its
/// `base_url`, and its access token unsealed from `access_token_key` as a
/// Bitbucket connection's is. `None` when the connection or its token is
/// gone.
async fn gitlab_credentials(
    app: &Reconciler,
    connection_id: &str,
) -> Result<Option<GitLabCredentials>> {
    let Some((base_url, access_token_key)) = sqlx::query_as::<_, (String, String)>(
        "SELECT base_url,access_token_key FROM gitlab_connections WHERE id=?",
    )
    .bind(connection_id)
    .fetch_optional(&app.database)
    .await?
    else {
        return Ok(None);
    };
    let Some(access_token) = runtime_secret(app, &access_token_key).await? else {
        return Ok(None);
    };
    Ok(Some(GitLabCredentials {
        base_url: reqwest::Url::parse(&base_url).with_context(|| {
            format!("GitLab connection {connection_id} has an invalid base URL")
        })?,
        access_token: secrecy::SecretString::from(access_token),
    }))
}

async fn runtime_secret(app: &Reconciler, key: &str) -> Result<Option<String>> {
    let sealed = sqlx::query_scalar::<_, String>("SELECT value FROM runtime_secrets WHERE key=?")
        .bind(key)
        .fetch_optional(&app.database)
        .await?;
    sealed
        .map(|value| {
            app.vault
                .open(&value)
                .context("could not decrypt runtime secret")
        })
        .transpose()
}

async fn system_event(
    app: &Reconciler,
    pool_id: Option<&str>,
    level: &str,
    event: &str,
    message: &str,
    metadata: Value,
) -> Result<()> {
    pool_event(&app.database, pool_id, level, event, message, metadata).await
}

async fn pool_event(
    database: &SqlitePool,
    pool_id: Option<&str>,
    level: &str,
    event: &str,
    message: &str,
    metadata: Value,
) -> Result<()> {
    runner_event(database, pool_id, None, level, event, message, metadata).await
}

/// An event of the pool, linked to runner row `runner_id` when there is one,
/// so the pool's Events list shows it in the runner's column.
async fn runner_event(
    database: &SqlitePool,
    pool_id: Option<&str>,
    runner_id: Option<&str>,
    level: &str,
    event: &str,
    message: &str,
    metadata: Value,
) -> Result<()> {
    sqlx::query("INSERT INTO runner_events (id,pool_id,runner_id,level,event,message,metadata,created_at) VALUES (?,?,?,?,?,?,?,?)")
        .bind(uuid::Uuid::new_v4().to_string())
        .bind(pool_id)
        .bind(runner_id)
        .bind(level)
        .bind(event)
        .bind(message)
        .bind(metadata.to_string())
        .bind(now_millis())
        .execute(database)
        .await?;
    Ok(())
}

async fn system_audit(
    app: &Reconciler,
    action: &str,
    target_type: &str,
    target_id: &str,
    metadata: Value,
) -> Result<()> {
    sqlx::query("INSERT INTO audit_events (id,actor_label,action,target_type,target_id,metadata,created_at) VALUES (?,'system',?,?,?,?,?)")
        .bind(uuid::Uuid::new_v4().to_string())
        .bind(action)
        .bind(target_type)
        .bind(target_id)
        .bind(metadata.to_string())
        .bind(now_millis())
        .execute(&app.database)
        .await?;
    Ok(())
}

fn active_status(status: &str) -> bool {
    matches!(
        status,
        "starting" | "online" | "idle" | "busy" | "paused" | "stopped"
    )
}

fn runner_needs_update(pool: &Pool, runner: &Runner) -> bool {
    runner.configuration_version < pool.configuration_version
}

fn idle_period_elapsed(now: i64, idle_timeout_minutes: i64, last_activity: i64) -> bool {
    now.saturating_sub(last_activity) >= idle_timeout_minutes.saturating_mul(60_000)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gridops_core::connect_database_path;

    fn pool(configuration_version: i64) -> Pool {
        Pool {
            id: "pool-1".into(),
            installation_id: 1,
            account_login: "octo-org".into(),
            scope: "organization".into(),
            name: "linux".into(),
            state: "active".into(),
            mode: "ephemeral".into(),
            provider: "docker".into(),
            providers: r#"["docker"]"#.into(),
            labels: "[]".into(),
            docker_image: "runner:latest".into(),
            tart_image: "gridops-macos-tahoe-base".into(),
            macos_runtime: "vm".into(),
            desired_count: 1,
            min_count: 0,
            max_count: 10,
            cpu_limit: 2.0,
            memory_limit_mb: 4096,
            runner_group_id: 1,
            ephemeral: true,
            paused: false,
            autoscaling_enabled: true,
            exclusive_labels: false,
            choose_first: false,
            choose_last: false,
            per_run_runners: false,
            queue_scale_factor: 1,
            idle_timeout_minutes: 5,
            configuration_version,
            provision_failure_count: 0,
            provision_retry_at: None,
            provision_circuit_open: false,
            wait_recorded: false,
        }
    }

    fn runner(configuration_version: i64) -> Runner {
        Runner {
            id: "runner-1".into(),
            installation_id: 1,
            name: "linux-1234".into(),
            container_id: None,
            github_runner_id: None,
            ci_platform: "github".into(),
            bitbucket_connection_id: None,
            bitbucket_runner_uuid: None,
            gitlab_connection_id: None,
            gitlab_runner_id: None,
            target_repository_id: None,
            target_run_id: None,
            repository_owner: None,
            repository_name: None,
            provider: "docker".into(),
            status: "online".into(),
            busy: false,
            last_job_id: None,
            configuration_version,
            updated_at: 1_000,
            fleet: false,
        }
    }

    #[test]
    fn bitbucket_runners_carry_the_labels_bitbucket_requires() -> Result<()> {
        let labels = bitbucket_runner_labels("toppan", &["gridops".into(), "toppan".into()])?;
        assert_eq!(
            labels,
            ["gridops", "gridops.toppan", "macos", "self.hosted"]
        );
        let deduplicated = bitbucket_runner_labels(
            "ios-builds",
            &["self.hosted".into(), "macos".into(), "xcode16".into()],
        )?;
        assert_eq!(
            deduplicated,
            ["gridops.ios.builds", "macos", "self.hosted", "xcode16"]
        );
        assert!(bitbucket_runner_labels("toppan", &["Self-Hosted".into()]).is_err());
        Ok(())
    }

    #[test]
    fn bitbucket_runners_that_never_registered_need_no_deregistration() {
        let mut failed = runner(1);
        failed.ci_platform = "bitbucket".into();
        failed.status = "failed".into();
        assert_eq!(bitbucket_registration(&failed), None);
        failed.bitbucket_runner_uuid = Some(String::new());
        assert_eq!(bitbucket_registration(&failed), None);
        failed.bitbucket_runner_uuid = Some("{0f3b2c1d-aaaa-bbbb-cccc-123456789abc}".into());
        assert_eq!(
            bitbucket_registration(&failed),
            Some("{0f3b2c1d-aaaa-bbbb-cccc-123456789abc}")
        );
    }

    #[tokio::test]
    async fn superseded_intents_are_cancelled_immediately_for_replanning() -> Result<()> {
        let directory_temp = tempfile::Builder::new()
            .prefix("gridops-superseded-intent-test-")
            .tempdir()?;
        let directory = directory_temp.path().to_path_buf();
        let database = connect_database_path(&directory.join("gridops.sqlite")).await?;
        sqlx::raw_sql(
            r#"
            INSERT INTO installations (id,account_id,account_login,account_type,target_type,repository_selection,created_at,updated_at)
              VALUES (1,1,'octo-org','Organization','Organization','all',1,1);
            INSERT INTO runner_pools (id,installation_id,name,scope,image,created_at,updated_at)
              VALUES ('pool-1',1,'linux','organization','runner:latest',1,1);
            INSERT INTO runners (id,pool_id,name,provider,ci_platform,os,architecture,status,ephemeral,configuration_version,runtime,created_at,updated_at)
              VALUES ('62000000-0000-4000-8000-000000000001','pool-1','linux-1','docker','github','linux','X64','starting',1,1,'vm',1,1);
            INSERT INTO fleet_operations (id,principal_kind,principal_scope,kind,idempotency_key,request_hash,status,created_at,updated_at)
              VALUES ('62000000-0000-4000-8000-000000000001','reconciler','controller:reconciler','submit_workload','runner:62000000-0000-4000-8000-000000000001','hash','queued',1,1);
            INSERT INTO pool_execution_profiles (id,pool_id,name,runtime_kind,execution_os,architecture,mode,image,cpu_millis,memory_mib,disk_bytes,created_at,updated_at)
              VALUES ('40000000-0000-4000-8000-000000000001','pool-1','linux','docker','linux','x64','ephemeral','runner:latest',2000,2048,0,1,1);
            INSERT INTO repositories (id,installation_id,owner,name,full_name,private,default_branch,html_url,last_synced_at,created_at,updated_at)
              VALUES (7,1,'octo-org','app','octo-org/app',0,'main','https://github.com/octo-org/app',1,1,1);
            INSERT INTO fleet_ci_targets (id,kind,canonical_key,installation_id,repository_id)
              VALUES ('30000000-0000-4000-8000-000000000001','github_repository','github:repository:1:7',1,7);
            INSERT INTO profile_ci_targets (profile_id,target_id,enabled)
              VALUES ('40000000-0000-4000-8000-000000000001','30000000-0000-4000-8000-000000000001',1);
            INSERT INTO workload_intents (id,workload_id,generation,kind,pool_id,profile_id,target_id,agent_run_id,expected_profile_revision,status,reason_code,created_at,updated_at)
              VALUES ('62000000-0000-4000-8000-000000000001','62000000-0000-4000-8000-000000000001',1,'ci_runner','pool-1','40000000-0000-4000-8000-000000000001','30000000-0000-4000-8000-000000000001',NULL,1,'queued','stale_profile_revision',1,1);
            "#,
        )
        .execute(&database)
        .await?;

        let service = gridops_core::fleet::FleetService::new(database.clone());
        fleet::retire_superseded_intents(&database, &service).await?;

        let intent: (String, Option<String>) = sqlx::query_as(
            "SELECT status,reason_code FROM workload_intents WHERE id='62000000-0000-4000-8000-000000000001'",
        )
        .fetch_one(&database)
        .await?;
        assert_eq!(intent.0, "cancelled");
        let runner: (String, Option<String>) = sqlx::query_as(
            "SELECT status,failure_reason FROM runners WHERE id='62000000-0000-4000-8000-000000000001'",
        )
        .fetch_one(&database)
        .await?;
        assert_eq!(runner.0, "failed");
        assert!(runner.1.is_some_and(|reason| reason.contains("replaced")));
        Ok(())
    }

    #[tokio::test]
    async fn orphaned_queued_jobs_of_a_completed_run_are_cancelled() -> Result<()> {
        let directory_temp = tempfile::Builder::new()
            .prefix("gridops-orphan-jobs-test-")
            .tempdir()?;
        let directory = directory_temp.path().to_path_buf();
        let database = connect_database_path(&directory.join("gridops.sqlite")).await?;
        sqlx::raw_sql(
            r#"
            INSERT INTO installations (id,account_id,account_login,account_type,target_type,repository_selection,created_at,updated_at)
              VALUES (1,1,'octo-org','Organization','Organization','all',1,1);
            INSERT INTO repositories (id,installation_id,owner,name,full_name,private,default_branch,html_url,last_synced_at,created_at,updated_at)
              VALUES (7,1,'octo-org','app','octo-org/app',0,'main','https://github.com/octo-org/app',1,1,1);
            INSERT INTO workflow_runs (id,repository_id,workflow_name,run_number,event,status,conclusion,head_sha,html_url,github_created_at,github_updated_at,created_at,updated_at)
              VALUES (500,7,'CI',1,'push','completed','success','abc','https://github.com/octo-org/app/actions/runs/500',1,1,1,1);
            INSERT INTO workflow_jobs (id,run_id,name,status,conclusion,labels,html_url,created_at,updated_at)
              VALUES (9001,500,'done','completed','success','[]','u',1,1),
                     (9002,500,'never ran','queued',NULL,'[]','u',1,1),
                     (9003,500,'in flight','in_progress',NULL,'[]','u',1,1);
            "#,
        )
        .execute(&database)
        .await?;

        cancel_orphaned_jobs(&database, 500).await?;

        let rows = sqlx::query(
            "SELECT id,status,conclusion FROM workflow_jobs WHERE run_id=500 ORDER BY id",
        )
        .fetch_all(&database)
        .await?;
        let summary: Vec<(i64, String, Option<String>)> = rows
            .iter()
            .map(|row| (row.get("id"), row.get("status"), row.get("conclusion")))
            .collect();
        assert_eq!(
            summary,
            vec![
                (9001, "completed".to_owned(), Some("success".to_owned())),
                (9002, "completed".to_owned(), Some("cancelled".to_owned())),
                (9003, "completed".to_owned(), Some("cancelled".to_owned())),
            ]
        );
        // Existing conclusions are never overwritten.
        assert_eq!(summary[0].2.as_deref(), Some("success"));
        Ok(())
    }

    #[tokio::test]
    async fn loads_whole_cpu_limits_stored_as_sqlite_integers() -> Result<()> {
        let directory_temp = tempfile::Builder::new()
            .prefix("gridops-cpu-limit-test-")
            .tempdir()?;
        let directory = directory_temp.path().to_path_buf();
        let database = connect_database_path(&directory.join("gridops.sqlite")).await?;
        sqlx::raw_sql(
            r#"
            INSERT INTO installations (id,account_id,account_login,account_type,target_type,repository_selection,created_at,updated_at)
              VALUES (1,1,'octo-org','Organization','Organization','all',1,1);
            INSERT INTO runner_pools (id,installation_id,name,scope,image,created_at,updated_at)
              VALUES ('pool-1',1,'linux','organization','runner:latest',1,1);
            "#,
        )
        .execute(&database)
        .await?;

        let storage_class =
            sqlx::query_scalar::<_, String>("SELECT typeof(cpu_limit) FROM runner_pools")
                .fetch_one(&database)
                .await?;
        assert_eq!(storage_class, "integer");
        let pools = load_pools(&database).await?;
        assert_eq!(pools.len(), 1);
        assert!((pools[0].cpu_limit - 2.0).abs() < f64::EPSILON);

        database.close().await;
        Ok(())
    }

    #[test]
    fn detects_outdated_runner_generations() {
        assert!(runner_needs_update(&pool(2), &runner(1)));
        assert!(!runner_needs_update(&pool(2), &runner(2)));
        assert!(!runner_needs_update(&pool(2), &runner(3)));
    }

    #[test]
    fn applies_idle_timeout_to_activity_not_heartbeats() {
        let five_minutes = 5 * 60_000;
        assert!(!idle_period_elapsed(1_000 + five_minutes - 1, 5, 1_000));
        assert!(idle_period_elapsed(1_000 + five_minutes, 5, 1_000));
    }

    #[test]
    fn selects_only_stopped_manager_containers_without_live_runner_records() {
        let manager_runner = |id: &str, state: &str, runner_id: &str| ManagedRunner {
            id: id.into(),
            state: state.into(),
            labels: HashMap::from([
                ("io.gridops.managed".into(), "true".into()),
                ("io.gridops.runner-id".into(), runner_id.into()),
            ]),
        };
        let managed = vec![
            manager_runner("created-orphan", "created", "deleted-runner"),
            manager_runner("exited-orphan", "exited", "missing-runner"),
            manager_runner("running-orphan", "running", "missing-running"),
            manager_runner("live-runner", "created", "live-runner"),
        ];
        let live = HashSet::from(["live-runner".to_owned()]);
        let ids = orphaned_manager_containers(&managed, &live)
            .into_iter()
            .map(|runner| runner.id.as_str())
            .collect::<Vec<_>>();
        assert_eq!(ids, vec!["created-orphan", "exited-orphan"]);
    }

    #[test]
    fn a_full_host_evicts_idle_runners_parked_on_repositories_without_work() {
        let repository = |repository_id: i64, queued: i64, active: i64| RepositoryCapacity {
            repository_id,
            installation_id: 1,
            owner: "octo".into(),
            name: format!("repo-{repository_id}"),
            queued,
            active,
            busy: 0,
            prioritised: 0,
            prioritised_since: None,
        };
        let parked = |id: &str, repository_id: i64| Runner {
            id: id.into(),
            target_repository_id: Some(repository_id),
            ..runner(1)
        };
        // Four idle runners fill the host while repositories 10 and 11 wait.
        let runners = vec![
            parked("runner-12", 12),
            parked("runner-13", 13),
            parked("runner-14", 14),
            parked("runner-15", 15),
        ];
        let mut capacities = vec![repository(10, 2, 0), repository(11, 2, 0)];
        capacities.extend((12..=15).map(|repository_id| repository(repository_id, 0, 1)));
        let providers = vec!["docker".to_owned(), "tart".to_owned()];
        let provider_capacities = vec![
            ProviderCapacity {
                provider: "docker".into(),
                queued: 4,
                active: 4,
                busy: 0,
            },
            ProviderCapacity {
                provider: "tart".into(),
                queued: 0,
                active: 0,
                busy: 0,
            },
        ];

        let evicted = surplus_runner(
            &runners,
            &capacities,
            &provider_capacities,
            &providers,
            1,
            Some("docker"),
        )
        .map(|runner| runner.id.as_str());
        assert_eq!(evicted, Some("runner-12"));
        // Freeing a Docker slot cannot help a full macOS host.
        assert!(
            surplus_runner(
                &runners,
                &capacities,
                &provider_capacities,
                &providers,
                1,
                Some("tart")
            )
            .is_none()
        );

        // Without queued work anywhere, idle runners are left alone.
        let idle = (12..=15)
            .map(|repository_id| repository(repository_id, 0, 1))
            .collect::<Vec<_>>();
        let quiet = vec![ProviderCapacity {
            provider: "docker".into(),
            queued: 0,
            active: 4,
            busy: 0,
        }];
        assert!(surplus_runner(&runners, &idle, &quiet, &providers, 1, Some("docker")).is_none());

        // A runner whose own repository has queued work is never the one evicted.
        let mut claimed = capacities.clone();
        claimed[2].queued = 1;
        let evicted = surplus_runner(
            &runners,
            &claimed,
            &provider_capacities,
            &providers,
            1,
            Some("docker"),
        )
        .map(|runner| runner.id.as_str());
        assert_eq!(evicted, Some("runner-13"));
    }

    #[test]
    fn only_host_capacity_exhaustion_frees_idle_runners() {
        assert!(host_capacity_exhausted(Some(
            "runner manager request failed (429 Too Many Requests) [host_capacity_exhausted]: Host runner limit reached (5/4 including reservations)."
        )));
        assert!(!host_capacity_exhausted(Some(
            "runner manager request failed (429 Too Many Requests) [host_disk_guardrail]: only 100 MB disk space remains"
        )));
        assert!(!host_capacity_exhausted(None));
    }

    #[test]
    fn a_manager_error_is_never_reported_without_a_reason() {
        // A timeout layer answers 408 with no body at all; the operator must
        // still learn what failed.
        assert_eq!(
            manager_failure(StatusCode::REQUEST_TIMEOUT, ""),
            "runner manager request failed (408 Request Timeout) [manager_error]: the runner manager answered without saying why"
        );
        assert_eq!(
            manager_failure(
                StatusCode::REQUEST_TIMEOUT,
                r#"{"code":"tart_start_timeout","error":"the Tart agent did not finish starting the macOS runner within 900 seconds"}"#
            ),
            "runner manager request failed (408 Request Timeout) [tart_start_timeout]: the Tart agent did not finish starting the macOS runner within 900 seconds"
        );
        assert_eq!(
            manager_failure(
                StatusCode::SERVICE_UNAVAILABLE,
                r#"{"code":"vm_slot_unavailable","error":"  "}"#
            ),
            "runner manager request failed (503 Service Unavailable) [vm_slot_unavailable]: the runner manager answered without saying why"
        );
        assert_eq!(
            manager_failure(StatusCode::BAD_GATEWAY, "upstream connect error"),
            "runner manager request failed (502 Bad Gateway) [manager_error]: upstream connect error"
        );
    }

    #[test]
    fn a_tart_start_that_found_no_vm_slot_is_deferred_not_counted_as_a_failed_start() {
        // Changed by #95 (it asserted the opposite after #87): the Tart agent
        // says this after its safety-net wait found every VM slot taken. A
        // start that waited for a slot is not a fault, so it is deferred like
        // a full host and never reaches the provisioning circuit.
        let no_slot = anyhow::anyhow!(
            "runner manager request failed (503 Service Unavailable) [vm_slot_unavailable]: no macOS VM slot became free within 600 seconds; the Mac allows two VMs at once, including VMs of other software"
        );
        assert!(deferred_manager_error(&no_slot));
        assert!(!host_capacity_exhausted(Some(&no_slot.to_string())));
        assert!(deferred_manager_error(&anyhow::anyhow!(
            "runner manager request failed (429 Too Many Requests) [host_capacity_exhausted]: Tart host budget would be exceeded"
        )));
    }

    const VM_SLOT_BUSY: &str = "runner manager request failed (429 Too Many Requests) [vm_slot_busy]: Waiting for a macOS VM slot: position 2 of 2 in the queue. 2 of 2 slots in use (GridOps runners: 1; other software: 1 — runner-warm-1 (ci)).";
    const VM_SLOT_UNAVAILABLE: &str = "runner manager request failed (503 Service Unavailable) [vm_slot_unavailable]: no macOS VM slot became free within 180 seconds; the Mac allows two VMs at once, including VMs of other software";

    #[test]
    fn a_start_refused_for_lack_of_a_vm_slot_is_deferred_not_failed() {
        assert!(deferred_manager_error(&anyhow::anyhow!(VM_SLOT_BUSY)));
        // A busy slot is not a full CPU or memory budget: idle runners of the
        // pool are not evicted for it.
        assert!(!host_capacity_exhausted(Some(VM_SLOT_BUSY)));
    }

    #[test]
    fn a_pool_waiting_for_a_vm_slot_asks_again_next_pass_to_keep_its_place() {
        let wait = pool_wait(Some(VM_SLOT_BUSY), None);
        assert_eq!(wait.retry_after_ms, None);
        assert_eq!(
            wait.reason.as_deref(),
            Some(
                "Waiting for a macOS VM slot: position 2 of 2 in the queue. 2 of 2 slots in use (GridOps runners: 1; other software: 1 — runner-warm-1 (ci))."
            )
        );
        // A Tart VM refused because GridOps's own budget on the Mac is full
        // waits in the same line, so it asks again next pass too.
        let tart_budget = "runner manager request failed (429 Too Many Requests) [host_capacity_exhausted]: Waiting for room on the Tart host: position 1 of 2 in the queue. Host runner limit reached (2/1 including reservations).";
        assert_eq!(
            pool_wait(Some(tart_budget), Some("tart")).retry_after_ms,
            None
        );
        // Other waits keep their half-minute pause.
        let full = pool_wait(
            Some(
                "runner manager request failed (429 Too Many Requests) [host_capacity_exhausted]: Host runner limit reached (5/4 including reservations).",
            ),
            Some("docker"),
        );
        assert_eq!(full.retry_after_ms, Some(30_000));
        assert_eq!(
            full.reason.as_deref(),
            Some("Host runner limit reached (5/4 including reservations).")
        );
        let no_slot_after_waiting = pool_wait(
            Some(
                "runner manager request failed (503 Service Unavailable) [vm_slot_unavailable]: no macOS VM slot became free within 180 seconds; the Mac allows two VMs at once, including VMs of other software",
            ),
            None,
        );
        assert_eq!(no_slot_after_waiting.retry_after_ms, Some(30_000));
        assert_eq!(pool_wait(None, None).reason, None);
    }

    async fn pool_row(
        database: &SqlitePool,
    ) -> Result<(String, i64, bool, Option<i64>, Option<String>)> {
        let row = sqlx::query(
            "SELECT p.state,p.provision_failure_count,p.provision_circuit_open,p.provision_retry_at,w.reason AS provision_wait_reason
             FROM runner_pools p LEFT JOIN runner_pool_waits w ON w.pool_id=p.id WHERE p.id='pool-1'",
        )
        .fetch_one(database)
        .await?;
        Ok((
            row.get("state"),
            row.get("provision_failure_count"),
            row.get("provision_circuit_open"),
            row.get("provision_retry_at"),
            row.get("provision_wait_reason"),
        ))
    }

    #[tokio::test]
    async fn waiting_for_a_vm_slot_never_opens_the_provisioning_circuit_and_says_why() -> Result<()>
    {
        let directory_temp = tempfile::Builder::new()
            .prefix("gridops-vm-slot-wait-")
            .tempdir()?;
        let directory = directory_temp.path().to_path_buf();
        let database = connect_database_path(&directory.join("gridops.sqlite")).await?;
        sqlx::raw_sql(
            r#"
            INSERT INTO installations (id,account_id,account_login,account_type,target_type,repository_selection,created_at,updated_at)
              VALUES (1,1,'octo-org','Organization','Organization','all',1,1);
            INSERT INTO runner_pools (id,installation_id,name,scope,image,created_at,updated_at)
              VALUES ('pool-1',1,'macos','organization','runner:latest',1,1);
            "#,
        )
        .execute(&database)
        .await?;

        // Many passes in a row find no slot: far more than the three failures
        // that open the circuit.
        for _ in 0..6 {
            let pool = load_pools(&database).await?.remove(0);
            defer_pool_capacity(&database, &pool, Some(VM_SLOT_BUSY), None).await?;
        }
        let (state, failures, circuit_open, retry_at, reason) = pool_row(&database).await?;
        assert_eq!(state, "waiting");
        assert_eq!((failures, circuit_open), (0, false));
        assert_eq!(retry_at, None, "the pool asks again on the next pass");
        assert!(
            reason.as_deref().is_some_and(
                |reason| reason.starts_with("Waiting for a macOS VM slot: position 2 of 2")
            ),
            "{reason:?}"
        );
        let events: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM runner_events WHERE pool_id='pool-1' AND event='Runner provisioning waiting'",
        )
        .fetch_one(&database)
        .await?;
        assert_eq!(
            events, 1,
            "one event when the wait begins, not one per pass"
        );

        database.close().await;
        Ok(())
    }

    // ---- The state a waiting pool is shown in (#102) ----

    #[test]
    fn a_pool_whose_start_waits_for_capacity_is_waiting_whatever_its_failures() {
        let refused_for_a_slot = PassOutcome {
            capacity_deferred: true,
            ..PassOutcome::default()
        };
        assert_eq!(pool_state(&refused_for_a_slot), "waiting");
        // Earlier failures, and a circuit opened by them, do not hide it.
        for (failure_count, circuit_open) in [(1, false), (2, false), (3, true), (7, true)] {
            let outcome = PassOutcome {
                circuit_open,
                failure_count,
                ..refused_for_a_slot
            };
            assert_eq!(pool_state(&outcome), "waiting", "{outcome:?}");
        }
        // Nor during the half-minute pause after a deferred start (the Tart
        // agent's own slot wait ran out): the pool is still waiting.
        for (failure_count, circuit_open) in [(0, false), (2, false), (3, true)] {
            let pausing = PassOutcome {
                circuit_open,
                failure_count,
                retry_deferred: true,
                wait_recorded: true,
                ..PassOutcome::default()
            };
            assert_eq!(pool_state(&pausing), "waiting", "{pausing:?}");
        }
    }

    #[test]
    fn a_wait_does_not_hide_a_real_block_and_a_failure_is_not_a_wait() {
        let waiting = PassOutcome {
            capacity_deferred: true,
            failure_count: 3,
            circuit_open: true,
            ..PassOutcome::default()
        };
        let paused = PassOutcome {
            paused: true,
            ..waiting
        };
        assert_eq!(pool_state(&paused), "paused");
        let provisioning_paused = PassOutcome {
            provisioning_paused: true,
            ..waiting
        };
        assert_eq!(pool_state(&provisioning_paused), "provisioning-paused");
        let host_off = PassOutcome {
            host_blocked: true,
            ..waiting
        };
        assert_eq!(
            pool_state(&host_off),
            gridops_core::builtin_host::POOL_STATE
        );

        // After a failure the pool backs off, or its circuit cools down.
        let backing_off = PassOutcome {
            retry_deferred: true,
            failure_count: 1,
            ..PassOutcome::default()
        };
        assert_eq!(pool_state(&backing_off), "backoff");
        let cooling_down = PassOutcome {
            retry_deferred: true,
            failure_count: 3,
            circuit_open: true,
            ..PassOutcome::default()
        };
        assert_eq!(pool_state(&cooling_down), "blocked");
        // An open circuit with no start waiting (nothing asked this pass) is blocked.
        let idle = PassOutcome {
            failure_count: 3,
            circuit_open: true,
            ..PassOutcome::default()
        };
        assert_eq!(pool_state(&idle), "blocked");
        // A pause set by a deferral with no failures behind it stays waiting.
        let deferred = PassOutcome {
            retry_deferred: true,
            ..PassOutcome::default()
        };
        assert_eq!(pool_state(&deferred), "waiting");
        assert_eq!(pool_state(&PassOutcome::default()), "active");
    }

    async fn seed_macos_pool(
        database: &SqlitePool,
        failures: i64,
        circuit_open: bool,
    ) -> Result<()> {
        sqlx::raw_sql(
            r#"
            INSERT INTO installations (id,account_id,account_login,account_type,target_type,repository_selection,created_at,updated_at)
              VALUES (1,1,'octo-org','Organization','Organization','all',1,1);
            INSERT INTO runner_pools (id,installation_id,name,scope,image,created_at,updated_at)
              VALUES ('pool-1',1,'macos','organization','runner:latest',1,1);
            "#,
        )
        .execute(database)
        .await?;
        // The circuit's cool-down has passed, so this pass probes again.
        sqlx::query(
            "UPDATE runner_pools SET provision_failure_count=?,provision_circuit_open=?,provision_retry_at=NULL,state=? WHERE id='pool-1'",
        )
        .bind(failures)
        .bind(circuit_open)
        .bind(if circuit_open { "blocked" } else { "backoff" })
        .execute(database)
        .await?;
        Ok(())
    }

    /// One reconciler pass for a pool whose start is deferred with `reason`,
    /// ending as `reconcile_pool` ends it.
    async fn pass_deferred_with(database: &SqlitePool, reason: &str) -> Result<()> {
        let pool = load_pools(database).await?.remove(0);
        defer_pool_capacity(database, &pool, Some(reason), None).await?;
        let outcome = PassOutcome {
            capacity_deferred: true,
            ..PassOutcome::for_pool(&pool, now_millis())
        };
        finish_pool_pass(database, &pool.id, pool_state(&outcome)).await
    }

    /// One pass in which the pool asks for nothing (it is pausing).
    async fn pass_without_a_start(database: &SqlitePool) -> Result<()> {
        let pool = load_pools(database).await?.remove(0);
        let outcome = PassOutcome::for_pool(&pool, now_millis());
        finish_pool_pass(database, &pool.id, pool_state(&outcome)).await
    }

    async fn waiting_events(database: &SqlitePool) -> Result<i64> {
        Ok(sqlx::query_scalar(
            "SELECT COUNT(*) FROM runner_events WHERE pool_id='pool-1' AND event='Runner provisioning waiting'",
        )
        .fetch_one(database)
        .await?)
    }

    /// #102's test: a pool whose circuit is still open from earlier failures
    /// waits in the Mac's VM slot queue. It is shown waiting, with its place
    /// in line, on every pass; the wait counts as no failure, and the circuit
    /// stays open until a start succeeds or fails.
    #[tokio::test]
    async fn a_pool_with_an_open_circuit_waiting_for_a_vm_slot_shows_waiting_and_why() -> Result<()>
    {
        let directory_temp = tempfile::Builder::new()
            .prefix("gridops-slot-wait-circuit-")
            .tempdir()?;
        let directory = directory_temp.path().to_path_buf();
        let database = connect_database_path(&directory.join("gridops.sqlite")).await?;
        seed_macos_pool(&database, 3, true).await?;

        for _ in 0..3 {
            pass_deferred_with(&database, VM_SLOT_BUSY).await?;
            let (state, failures, circuit_open, retry_at, reason) = pool_row(&database).await?;
            assert_eq!(state, "waiting");
            assert!(
                reason.as_deref().is_some_and(
                    |reason| reason.starts_with("Waiting for a macOS VM slot: position 2 of 2")
                ),
                "{reason:?}"
            );
            assert_eq!(
                (failures, circuit_open),
                (3, true),
                "a wait is not a failure"
            );
            assert_eq!(retry_at, None, "the pool asks again on the next pass");
        }
        assert_eq!(
            waiting_events(&database).await?,
            1,
            "one event when the wait begins"
        );

        // The agent's own slot wait ran out: the pool pauses half a minute
        // and is still waiting, with its reason, through the pause.
        pass_deferred_with(&database, VM_SLOT_UNAVAILABLE).await?;
        pass_without_a_start(&database).await?;
        let (state, failures, circuit_open, retry_at, reason) = pool_row(&database).await?;
        assert_eq!(state, "waiting");
        assert!(reason.is_some_and(|reason| reason.starts_with("no macOS VM slot became free")));
        assert_eq!((failures, circuit_open), (3, true));
        assert!(retry_at.is_some());

        // A start that then fails ends the wait: the circuit cools down again.
        let pool = load_pools(&database).await?.remove(0);
        record_provision_failure(&database, &pool).await?;
        pass_without_a_start(&database).await?;
        let (state, failures, circuit_open, _, reason) = pool_row(&database).await?;
        assert_eq!(
            (state.as_str(), failures, circuit_open),
            ("blocked", 4, true)
        );
        assert_eq!(reason, None);

        database.close().await;
        Ok(())
    }

    /// The same with earlier failures but no open circuit: through the pause
    /// after a deferred start it is waiting, not backing off.
    #[tokio::test]
    async fn a_pool_with_earlier_failures_waiting_for_a_vm_slot_is_waiting_not_backing_off()
    -> Result<()> {
        let directory_temp = tempfile::Builder::new()
            .prefix("gridops-slot-wait-failures-")
            .tempdir()?;
        let directory = directory_temp.path().to_path_buf();
        let database = connect_database_path(&directory.join("gridops.sqlite")).await?;
        seed_macos_pool(&database, 1, false).await?;

        pass_deferred_with(&database, VM_SLOT_BUSY).await?;
        let (state, failures, _, _, reason) = pool_row(&database).await?;
        assert_eq!((state.as_str(), failures), ("waiting", 1));
        assert!(reason.is_some());

        pass_deferred_with(&database, VM_SLOT_UNAVAILABLE).await?;
        pass_without_a_start(&database).await?;
        let (state, failures, _, _, reason) = pool_row(&database).await?;
        assert_eq!((state.as_str(), failures), ("waiting", 1));
        assert!(reason.is_some_and(|reason| reason.starts_with("no macOS VM slot became free")));

        // A failure's own backoff is still shown as backoff.
        let pool = load_pools(&database).await?.remove(0);
        record_provision_failure(&database, &pool).await?;
        pass_without_a_start(&database).await?;
        let (state, failures, _, _, reason) = pool_row(&database).await?;
        assert_eq!((state.as_str(), failures), ("backoff", 2));
        assert_eq!(reason, None);

        database.close().await;
        Ok(())
    }

    #[test]
    fn deferred_github_cleanup_uses_bounded_backoff() {
        assert_eq!(github_cleanup_backoff_ms(1), 30_000);
        assert_eq!(github_cleanup_backoff_ms(2), 60_000);
        assert_eq!(github_cleanup_backoff_ms(8), 3_600_000);
        assert_eq!(github_cleanup_backoff_ms(i64::MAX), 3_600_000);
    }

    #[test]
    fn provisioning_failures_back_off_before_opening_the_circuit() {
        assert_eq!(provision_backoff_ms(1), 30_000);
        assert_eq!(provision_backoff_ms(2), 60_000);
        assert_eq!(provision_backoff_ms(3), 120_000);
    }

    #[test]
    fn open_circuits_cool_down_instead_of_blocking_forever() {
        assert_eq!(provision_failure_policy(1), (false, 30_000));
        assert_eq!(provision_failure_policy(2), (false, 60_000));
        assert_eq!(
            provision_failure_policy(3),
            (true, PROVISION_CIRCUIT_COOLDOWN_MS)
        );
        assert_eq!(
            provision_failure_policy(9),
            (true, PROVISION_CIRCUIT_COOLDOWN_MS)
        );
    }

    #[test]
    fn recognizes_github_not_found_errors() {
        assert!(github_not_found(&anyhow::anyhow!(
            "GitHub API request failed (404 Not Found): {{\"message\":\"Not Found\"}}"
        )));
        assert!(!github_not_found(&anyhow::anyhow!(
            "GitHub API request failed (502 Bad Gateway): Server Error"
        )));
    }

    #[tokio::test]
    async fn stale_runs_are_revisited_until_github_reports_them_finished() -> Result<()> {
        let directory_temp = tempfile::Builder::new()
            .prefix("gridops-reconciler-test-")
            .tempdir()?;
        let directory = directory_temp.path().to_path_buf();
        let database = connect_database_path(&directory.join("gridops.sqlite")).await?;
        sqlx::raw_sql(
            r#"
            INSERT INTO installations (id,account_id,account_login,account_type,target_type,repository_selection,created_at,updated_at)
              VALUES (1,1,'octo','User','User','all',1,1);
            INSERT INTO repositories (id,installation_id,owner,name,full_name,private,default_branch,html_url,last_synced_at,created_at,updated_at)
              VALUES
              (10,1,'octo','app','octo/app',0,'main','https://github.com/octo/app',1,1,1),
              (11,1,'octo','other','octo/other',0,'main','https://github.com/octo/other',1,1,1);
            INSERT INTO workflow_runs (id,repository_id,workflow_name,run_number,event,status,conclusion,head_sha,html_url,github_created_at,github_updated_at,created_at,updated_at)
              VALUES
              (20,10,'CI',1,'push','queued',NULL,'a','https://github.com/octo/app/actions/runs/20',1,1,1,30),
              (21,10,'CI',2,'push','completed','success','b','https://github.com/octo/app/actions/runs/21',1,1,1,10),
              (22,10,'CI',3,'push','completed','success','c','https://github.com/octo/app/actions/runs/22',1,1,1,20),
              (23,10,'CI',4,'push','in_progress',NULL,'d','https://github.com/octo/app/actions/runs/23',1,1,1,5),
              (24,11,'CI',1,'push','queued',NULL,'e','https://github.com/octo/other/actions/runs/24',1,1,1,1);
            INSERT INTO workflow_jobs (id,run_id,name,status,conclusion,labels,html_url,created_at,updated_at)
              VALUES
              (30,20,'build','queued',NULL,'[]','https://github.com/octo/app/actions/runs/20/job/30',1,1),
              (31,21,'build','queued',NULL,'[]','https://github.com/octo/app/actions/runs/21/job/31',1,1),
              (32,22,'build','completed','success','[]','https://github.com/octo/app/actions/runs/22/job/32',1,1),
              (33,23,'build','in_progress',NULL,'[]','https://github.com/octo/app/actions/runs/23/job/33',1,1);
            "#,
        )
        .execute(&database)
        .await?;

        // Run 22 is finished everywhere and run 24 belongs to another
        // repository; run 21 is completed but its job never caught up.
        assert_eq!(
            stale_run_ids(&database, 10, &HashSet::new()).await?,
            vec![23, 21, 20]
        );
        assert_eq!(
            stale_run_ids(&database, 10, &HashSet::from([23])).await?,
            vec![21, 20]
        );

        close_missing_run(&database, 20).await?;
        let (status, conclusion) = sqlx::query_as::<_, (String, Option<String>)>(
            "SELECT status,conclusion FROM workflow_jobs WHERE id=30",
        )
        .fetch_one(&database)
        .await?;
        assert_eq!(
            (status.as_str(), conclusion.as_deref()),
            ("completed", Some("cancelled"))
        );
        assert_eq!(
            stale_run_ids(&database, 10, &HashSet::new()).await?,
            vec![23, 21]
        );

        database.close().await;
        Ok(())
    }

    #[tokio::test]
    async fn queued_jobs_are_assigned_to_one_label_compatible_pool() -> Result<()> {
        let directory_temp = tempfile::Builder::new()
            .prefix("gridops-reconciler-test-")
            .tempdir()?;
        let directory = directory_temp.path().to_path_buf();
        let database = connect_database_path(&directory.join("gridops.sqlite")).await?;
        sqlx::raw_sql(
            r#"
            INSERT INTO installations (id,account_id,account_login,account_type,target_type,repository_selection,created_at,updated_at)
              VALUES
              (1,1,'octo-org','Organization','Organization','all',1,1),
              (2,2,'other-org','Organization','Organization','selected',1,1);
            INSERT INTO repositories (id,installation_id,owner,name,full_name,private,default_branch,html_url,last_synced_at,created_at,updated_at)
              VALUES
              (10,1,'octo-org','gridops','octo-org/gridops',0,'master','https://github.com/octo-org/gridops',1,1,1),
              (11,2,'other-org','other','other-org/other',0,'master','https://github.com/other-org/other',1,1,1);
            INSERT INTO runner_pools (id,installation_id,repository_id,name,scope,labels,image,autoscaling_enabled,created_at,updated_at)
              VALUES
              ('pool-a',1,10,'pool-a','repository','["docker","pool-a"]','runner:latest',1,1,1),
              ('pool-b',1,10,'pool-b','repository','["gpu","pool-b"]','runner:latest',1,2,2),
              ('pool-org',1,NULL,'pool-org','organization','["org-only","pool-org"]','runner:latest',1,0,0);
            INSERT INTO runner_pool_repositories (pool_id,repository_id,created_at)
              VALUES ('pool-a',10,1),('pool-a',11,2),('pool-b',10,1);
            INSERT INTO workflow_runs (id,repository_id,workflow_name,run_number,event,status,head_sha,html_url,github_created_at,github_updated_at,created_at,updated_at)
              VALUES
              (20,10,'CI',1,'push','queued','abc123','https://github.com/octo-org/gridops/actions/runs/20',1,1,1,1),
              (21,11,'CI',2,'push','queued','def456','https://github.com/octo-org/other/actions/runs/21',1,1,1,1);
            INSERT INTO workflow_jobs (id,run_id,name,status,labels,html_url,created_at,updated_at)
              VALUES
              (30,20,'generic','queued','["self-hosted","linux"]','https://github.com/octo-org/gridops/actions/runs/20/job/30',1,1),
              (31,20,'docker','queued','["self-hosted","docker"]','https://github.com/octo-org/gridops/actions/runs/20/job/31',1,1),
              (32,20,'gpu','queued','["self-hosted","pool-b"]','https://github.com/octo-org/gridops/actions/runs/20/job/32',1,1),
              (33,20,'org','queued','["self-hosted","org-only"]','https://github.com/octo-org/gridops/actions/runs/20/job/33',1,1),
              (34,20,'unmatched','queued','["self-hosted","unmatched"]','https://github.com/octo-org/gridops/actions/runs/20/job/34',1,1),
              (35,20,'wrong-os','queued','["self-hosted","windows"]','https://github.com/octo-org/gridops/actions/runs/20/job/35',1,1);
            INSERT INTO workflow_jobs (id,run_id,name,status,labels,html_url,created_at,updated_at)
              VALUES (36,21,'other','queued','["self-hosted","pool-a"]','https://github.com/octo-org/other/actions/runs/21/job/36',1,1);
            INSERT INTO runners (id,pool_id,target_repository_id,name,status,created_at,updated_at)
              VALUES
              ('runner-a','pool-a',10,'pool-a-one','online',1,1),
              ('runner-b','pool-a',10,'pool-a-two','online',1,1);
            "#,
        )
        .execute(&database)
        .await?;

        let mut pool_a = pool(1);
        pool_a.id = "pool-a".into();
        let mut pool_b = pool(1);
        pool_b.id = "pool-b".into();
        let mut pool_org = pool(1);
        pool_org.id = "pool-org".into();

        assert_eq!(assigned_queued_jobs(&database, &pool_a.id).await?, 3);
        assert_eq!(assigned_queued_jobs(&database, &pool_b.id).await?, 1);
        assert_eq!(assigned_queued_jobs(&database, &pool_org.id).await?, 1);
        let target = next_runner_repository(&database, &pool_a.id, 1)
            .await?
            .context("multi-repository pool should have a target")?;
        assert_eq!(target.repository_id, 11);
        assert_eq!(target.installation_id, 2);
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM runner_pool_installations WHERE pool_id='pool-a'",
            )
            .fetch_one(&database)
            .await?,
            2
        );

        database.close().await;
        Ok(())
    }

    #[tokio::test]
    async fn an_idle_pool_scales_for_jobs_a_full_pool_cannot_take() -> Result<()> {
        // Issue #42: the older pool is at its maximum of 4 with every runner
        // busy, and the newer pool, which carries the same label, sits idle.
        let directory_temp = tempfile::Builder::new()
            .prefix("gridops-reconciler-test-")
            .tempdir()?;
        let directory = directory_temp.path().to_path_buf();
        let database = connect_database_path(&directory.join("gridops.sqlite")).await?;
        sqlx::raw_sql(
            r#"
            INSERT INTO installations (id,account_id,account_login,account_type,target_type,repository_selection,created_at,updated_at)
              VALUES (1,1,'octo-org','Organization','Organization','all',1,1);
            INSERT INTO repositories (id,installation_id,owner,name,full_name,private,default_branch,html_url,last_synced_at,created_at,updated_at)
              VALUES (10,1,'octo-org','gridops','octo-org/gridops',0,'master','https://github.com/octo-org/gridops',1,1,1);
            INSERT INTO runner_pools (id,installation_id,repository_id,name,scope,labels,image,desired_count,max_count,autoscaling_enabled,created_at,updated_at)
              VALUES
              ('older',1,NULL,'older','organization','["shared"]','runner:latest',4,4,1,1,1),
              ('newer',1,NULL,'newer','organization','["shared"]','runner:latest',0,10,1,2,2);
            INSERT INTO workflow_runs (id,repository_id,workflow_name,run_number,event,status,head_sha,html_url,github_created_at,github_updated_at,created_at,updated_at)
              VALUES (20,10,'CI',1,'push','queued','abc123','https://github.com/octo-org/gridops/actions/runs/20',1,1,1,1);
            INSERT INTO workflow_jobs (id,run_id,name,status,labels,html_url,created_at,updated_at)
              VALUES (30,20,'waiting','queued','["self-hosted","shared"]','https://github.com/octo-org/gridops/actions/runs/20/job/30',1,1);
            INSERT INTO runners (id,pool_id,name,status,busy,created_at,updated_at)
              VALUES
              ('older-1','older','older-1','busy',1,1,1),
              ('older-2','older','older-2','busy',1,1,1),
              ('older-3','older','older-3','busy',1,1,1),
              ('older-4','older','older-4','busy',1,1,1);
            "#,
        )
        .execute(&database)
        .await?;

        assert_eq!(assigned_queued_jobs(&database, "older").await?, 0);
        let queued = assigned_queued_jobs(&database, "newer").await?;
        assert_eq!(queued, 1);
        // What maybe_scale_up asks of the newer pool: desired 0, nothing busy.
        assert_eq!(scale_up_target(0, 0, queued, 1, 10), 1);
        let providers = vec!["docker".to_owned()];
        let labels = vec!["shared".to_owned()];
        let capacity = provider_capacities(&database, "newer", &providers, &labels).await?;
        assert_eq!(
            capacity
                .iter()
                .map(|capacity| provider_capacity_deficit(capacity, 1))
                .sum::<i64>(),
            1
        );

        database.close().await;
        Ok(())
    }

    /// Organization `octo-org` (installation 1), its repository 10 and the
    /// queued run 20, for the #310 tests.
    const CHOOSE_BASE: &str = r#"
        INSERT INTO installations (id,account_id,account_login,account_type,target_type,repository_selection,created_at,updated_at)
          VALUES (1,1,'octo-org','Organization','Organization','all',1,1);
        INSERT INTO repositories (id,installation_id,owner,name,full_name,private,default_branch,html_url,last_synced_at,created_at,updated_at)
          VALUES (10,1,'octo-org','app','octo-org/app',0,'main','https://github.com/octo-org/app',1,1,1);
        INSERT INTO workflow_runs (id,repository_id,workflow_name,run_number,event,status,head_sha,html_url,github_created_at,github_updated_at,created_at,updated_at)
          VALUES (20,10,'CI',1,'push','queued','abc','https://github.com/octo-org/app/actions/runs/20',1,1,1,1);
    "#;

    /// Every pool's desired count, by pool id.
    async fn desired_counts(database: &SqlitePool) -> Result<Vec<(String, i64)>> {
        Ok(
            sqlx::query_as("SELECT id,desired_count FROM runner_pools ORDER BY id")
                .fetch_all(database)
                .await?,
        )
    }

    fn counts(expected: &[(&str, i64)]) -> Vec<(String, i64)> {
        expected
            .iter()
            .map(|(id, count)| ((*id).to_owned(), *count))
            .collect()
    }

    /// #310, AC4: the reconciler takes pools in tier order (first-marked,
    /// unmarked, last-marked; then oldest), and its scale-up raises the
    /// first-marked pool, and the unmarked one only once the first-marked
    /// pool is at its max.
    #[tokio::test]
    async fn the_reconciler_takes_pools_in_choose_order_and_scales_up_the_first_with_room()
    -> Result<()> {
        let directory_temp = tempfile::Builder::new()
            .prefix("gridops-choose-order-")
            .tempdir()?;
        let directory = directory_temp.path().to_path_buf();
        let database = connect_database_path(&directory.join("gridops.sqlite")).await?;
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "{CHOOSE_BASE}{}",
            r#"
            INSERT INTO runner_pools (id,installation_id,name,scope,labels,image,desired_count,max_count,queue_scale_factor,autoscaling_enabled,created_at,updated_at)
              VALUES
              ('last',1,'last','organization','["shared"]','runner:latest',0,2,1,1,1,1),
              ('plain',1,'plain','organization','["shared"]','runner:latest',0,2,1,1,2,2),
              ('first',1,'first','organization','["shared"]','runner:latest',0,2,1,1,3,3),
              ('plain-2',1,'plain-2','organization','["shared"]','runner:latest',0,2,1,1,4,4);
            UPDATE runner_pools SET choose_last=1 WHERE id='last';
            UPDATE runner_pools SET choose_first=1 WHERE id='first';
            INSERT INTO workflow_jobs (id,run_id,name,status,labels,html_url,created_at,updated_at)
              VALUES (30,20,'build','queued','["self-hosted","shared"]','https://github.com/octo-org/app/actions/runs/20/job/30',1,1);
            "#
        )))
        .execute(&database)
        .await?;

        let order = load_pools(&database)
            .await?
            .into_iter()
            .map(|pool| pool.id)
            .collect::<Vec<_>>();
        assert_eq!(order, ["first", "plain", "plain-2", "last"]);

        let app = reconciler_with_github(database.clone(), "http://127.0.0.1:9")?;
        let scale_up_pass = || async {
            for pool in load_pools(&database).await? {
                let current = runners(&app, &pool.id).await?;
                maybe_scale_up(&app, &pool, &current).await?;
            }
            Result::<()>::Ok(())
        };
        scale_up_pass().await?;
        assert_eq!(
            desired_counts(&database).await?,
            counts(&[("first", 1), ("last", 0), ("plain", 0), ("plain-2", 0)])
        );

        // 'first' at its max: both its runners are busy. The next pass raises
        // the older unmarked pool, not the last-marked one.
        sqlx::raw_sql(
            "INSERT INTO runners (id,pool_id,name,status,busy,created_at,updated_at)
               VALUES ('first-1','first','first-1','busy',1,1,1),('first-2','first','first-2','busy',1,1,1);",
        )
        .execute(&database)
        .await?;
        scale_up_pass().await?;
        assert_eq!(
            desired_counts(&database).await?,
            counts(&[("first", 1), ("last", 0), ("plain", 1), ("plain-2", 0)])
        );

        database.close().await;
        Ok(())
    }

    /// #310, AC5 as the architecture review ruled it (handoff-A finding 3): a
    /// last-marked pool, once its idle delay has passed, lowers its desired
    /// count to its own demand (busy runners plus the queued jobs it owns,
    /// scaled as scale-up scales them) even while one of its runners is busy.
    /// Unmarked and first-marked pools keep today's rule: no scale-down while
    /// a runner is busy.
    #[tokio::test]
    async fn only_a_choose_last_pool_sheds_idle_runners_to_its_own_demand_while_one_is_busy()
    -> Result<()> {
        let directory_temp = tempfile::Builder::new()
            .prefix("gridops-choose-drain-")
            .tempdir()?;
        let directory = directory_temp.path().to_path_buf();
        let database = connect_database_path(&directory.join("gridops.sqlite")).await?;
        let now = now_millis();
        let runners_of = |pool: &str| {
            (0..4)
                .map(|index| {
                    let busy = i64::from(index == 0);
                    let status = if index == 0 { "busy" } else { "online" };
                    format!(
                        "INSERT INTO runners (id,pool_id,name,status,busy,created_at,updated_at)
                           VALUES ('{pool}-{index}','{pool}','{pool}-{index}','{status}',{busy},1,{now});"
                    )
                })
                .collect::<Vec<_>>()
                .concat()
        };
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "{CHOOSE_BASE}{}{}{}{}",
            r#"
            INSERT INTO runner_pools (id,installation_id,name,scope,labels,image,desired_count,min_count,max_count,queue_scale_factor,idle_timeout_minutes,autoscaling_enabled,created_at,updated_at)
              VALUES
              ('last',1,'last','organization','["overflow"]','runner:latest',4,0,10,2,5,1,1,1),
              ('plain',1,'plain','organization','["shared"]','runner:latest',4,0,10,1,5,1,2,2),
              ('first',1,'first','organization','["shared"]','runner:latest',4,0,10,1,5,1,3,3);
            UPDATE runner_pools SET choose_last=1 WHERE id='last';
            UPDATE runner_pools SET choose_first=1 WHERE id='first';
            INSERT INTO workflow_jobs (id,run_id,name,status,labels,html_url,created_at,updated_at)
              VALUES (30,20,'overflow','queued','["self-hosted","overflow"]','https://github.com/octo-org/app/actions/runs/20/job/30',1,1);
            "#,
            runners_of("last"),
            runners_of("plain"),
            runners_of("first"),
        )))
        .execute(&database)
        .await?;
        let app = reconciler_with_github(database.clone(), "http://127.0.0.1:9")?;
        let scale_down_pass = || async {
            for pool in load_pools(&database).await? {
                let current = runners(&app, &pool.id).await?;
                maybe_scale_down(&app, &pool, &current).await?;
            }
            Result::<()>::Ok(())
        };

        // Within the idle delay nothing is shed.
        scale_down_pass().await?;
        assert_eq!(
            desired_counts(&database).await?,
            counts(&[("first", 4), ("last", 4), ("plain", 4)])
        );

        // Once it has passed, 'last' drops to 1 busy + 1 owned job × factor 2;
        // the other two keep their runners, as one of each is busy.
        sqlx::query("UPDATE runners SET updated_at=1")
            .execute(&database)
            .await?;
        scale_down_pass().await?;
        assert_eq!(
            desired_counts(&database).await?,
            counts(&[("first", 4), ("last", 3), ("plain", 4)])
        );
        let audits: Vec<(String, String)> = sqlx::query_as(
            "SELECT target_id,metadata FROM audit_events WHERE action='runner_pool.autoscaled_down'",
        )
        .fetch_all(&database)
        .await?;
        assert_eq!(audits.len(), 1, "{audits:?}");
        assert_eq!(audits[0].0, "last");
        assert_eq!(
            serde_json::from_str::<Value>(&audits[0].1)?["desiredCount"],
            3
        );

        database.close().await;
        Ok(())
    }

    /// A fake GitHub: answers each path-and-query in `routes` with its JSON
    /// and anything else with 404, and keeps every request it got, in order.
    async fn fake_github(
        routes: Vec<(String, Value)>,
    ) -> Result<(String, Arc<std::sync::Mutex<Vec<String>>>)> {
        let routes = Arc::new(routes.into_iter().collect::<HashMap<_, _>>());
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorded = Arc::clone(&seen);
        let app = axum::Router::new().fallback(move |uri: axum::http::Uri| {
            let routes = Arc::clone(&routes);
            let recorded = Arc::clone(&recorded);
            async move {
                let path = uri
                    .path_and_query()
                    .map_or_else(|| uri.path().to_owned(), ToString::to_string);
                recorded
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(path.clone());
                match routes.get(&path) {
                    Some(body) => (axum::http::StatusCode::OK, axum::Json(body.clone())),
                    None => (
                        axum::http::StatusCode::NOT_FOUND,
                        axum::Json(json!({ "message": "Not Found" })),
                    ),
                }
            }
        });
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
        let url = format!("http://{}", listener.local_addr()?);
        tokio::spawn(async move { axum::serve(listener, app).await });
        Ok((url, seen))
    }

    /// A reconciler whose GitHub is the fake at `github_url`.
    fn reconciler_with_github(database: SqlitePool, github_url: &str) -> Result<Reconciler> {
        let config = Config::from_env()?.with_github_api_url(reqwest::Url::parse(github_url)?);
        Ok(Reconciler {
            github: GitHubClient::new(config.clone())?,
            config,
            database,
            bitbucket: BitbucketClient::new()?,
            gitlab: Arc::new(gridops_core::gitlab::fake::FakeGitLab::default()),
            vault: Vault::new([0; 32], b"reconciler-test".to_vec()),
            http: reqwest::Client::new(),
            pass: Arc::default(),
            tart: Arc::new(tart_lane::TartLane::new(
                Arc::default(),
                tart_lane::SLOT_WATCH_INTERVAL,
            )),
            sightings: Arc::default(),
            early: Arc::default(),
            demands: Arc::default(),
            kept_places: Arc::default(),
        })
    }

    fn github_job(
        id: i64,
        run_id: i64,
        attempt: i64,
        status: &str,
        conclusion: Option<&str>,
    ) -> Value {
        json!({
            "id": id, "run_id": run_id, "run_attempt": attempt, "name": format!("build-{id}"),
            "status": status, "conclusion": conclusion, "labels": ["self-hosted", "linux"],
            "html_url": format!("https://github.com/octo/app/actions/runs/{run_id}/job/{id}"),
            "started_at": "2026-11-01T14:00:00Z",
            "completed_at": conclusion.map(|_| "2026-11-01T14:08:00Z"),
        })
    }

    const REPAIR_BASE: &str = r#"
        INSERT INTO installations (id,account_id,account_login,account_type,target_type,repository_selection,created_at,updated_at)
          VALUES (1,1,'octo','Organization','Organization','all',1,1);
        INSERT INTO repositories (id,installation_id,owner,name,full_name,private,default_branch,html_url,last_synced_at,created_at,updated_at)
          VALUES (10,1,'octo','app','octo/app',0,'main','https://github.com/octo/app',1,1,1);
    "#;

    async fn job_state(
        database: &SqlitePool,
        id: i64,
    ) -> Result<(String, Option<String>, Option<i64>, Option<i64>)> {
        Ok(sqlx::query_as(
            "SELECT job.status,job.conclusion,sync.run_attempt,sync.confirmed_at
               FROM workflow_jobs job LEFT JOIN workflow_job_sync sync ON sync.job_id=job.id
              WHERE job.id=?",
        )
        .bind(id)
        .fetch_one(database)
        .await?)
    }

    /// #33 through the poll: GitHub lists only the newest attempt's jobs
    /// unless asked for all of them, so an attempt-1 job whose completion was
    /// missed (here a row from before attempts were stored) stayed queued.
    #[tokio::test]
    async fn a_poll_after_a_rerun_records_how_the_earlier_attempt_ended() -> Result<()> {
        let directory_temp = tempfile::Builder::new()
            .prefix("gridops-rerun-poll-test-")
            .tempdir()?;
        let directory = directory_temp.path().to_path_buf();
        let database = connect_database_path(&directory.join("gridops.sqlite")).await?;
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            r#"{REPAIR_BASE}
            INSERT INTO workflow_runs (id,repository_id,workflow_name,run_number,run_attempt,event,status,head_sha,html_url,github_created_at,github_updated_at,created_at,updated_at)
              VALUES (41,10,'CI',7,1,'push','in_progress','abc','https://github.com/octo/app/actions/runs/41',1,1,1,1);
            INSERT INTO workflow_jobs (id,run_id,name,status,labels,html_url,created_at,updated_at)
              VALUES (401,41,'build-401','queued','["self-hosted","linux"]','https://github.com/octo/app/actions/runs/41/job/401',1,1);
            "#
        )))
        .execute(&database)
        .await?;
        let run = json!({
            "id": 41, "workflow_id": 3, "name": "CI", "run_number": 7, "run_attempt": 2,
            "event": "push", "status": "in_progress", "conclusion": null, "head_branch": "main",
            "head_sha": "abc", "html_url": "https://github.com/octo/app/actions/runs/41",
            "run_started_at": "2026-11-01T15:00:00Z", "created_at": "2026-11-01T14:00:00Z",
            "updated_at": "2026-11-01T15:00:00Z",
        });
        let (url, _) = fake_github(vec![
            (
                "/repos/octo/app/actions/runs?per_page=50".into(),
                json!({ "workflow_runs": [run] }),
            ),
            (
                "/repos/octo/app/actions/runs/41/jobs?filter=latest&per_page=100&page=1".into(),
                json!({ "jobs": [github_job(402, 41, 2, "queued", None)] }),
            ),
            (
                "/repos/octo/app/actions/runs/41/jobs?filter=all&per_page=100&page=1".into(),
                json!({ "jobs": [
                    github_job(401, 41, 1, "completed", Some("failure")),
                    github_job(402, 41, 2, "queued", None),
                ] }),
            ),
        ])
        .await?;
        let app = reconciler_with_github(database.clone(), &url)?;
        let repository = Repository {
            id: 10,
            installation_id: 1,
            owner: "octo".into(),
            name: "app".into(),
            full_name: "octo/app".into(),
        };

        sync_repository_workflows(&app, &repository, "installation-token").await?;

        let (status, conclusion, attempt, confirmed) = job_state(&database, 401).await?;
        assert_eq!(
            (status.as_str(), conclusion.as_deref(), attempt),
            ("completed", Some("failure"), Some(1))
        );
        assert!(confirmed.is_some());
        let (status, _, attempt, _) = job_state(&database, 402).await?;
        assert_eq!((status.as_str(), attempt), ("queued", Some(2)));
        // The only job waiting is the live attempt's.
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT id FROM workflow_jobs WHERE status='queued' ORDER BY id"
            )
            .fetch_all(&database)
            .await?,
            [402]
        );

        database.close().await;
        Ok(())
    }

    /// #33 and #34: jobs open for longer than the check age without word from
    /// GitHub are asked about one by one, the oldest queued job of an
    /// unfinished run first, and GitHub's answer is recorded.
    #[tokio::test]
    async fn the_job_check_asks_github_about_the_oldest_unconfirmed_jobs_first() -> Result<()> {
        let directory_temp = tempfile::Builder::new()
            .prefix("gridops-job-check-test-")
            .tempdir()?;
        let directory = directory_temp.path().to_path_buf();
        let database = connect_database_path(&directory.join("gridops.sqlite")).await?;
        let now = now_millis();
        let ago = |minutes: i64| now - minutes * 60_000;
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            r#"{REPAIR_BASE}
            INSERT INTO workflow_runs (id,repository_id,workflow_name,run_number,run_attempt,event,status,conclusion,head_sha,html_url,github_created_at,github_updated_at,created_at,updated_at)
              VALUES
              (50,10,'CI',1,1,'push','in_progress',NULL,'a','https://github.com/octo/app/actions/runs/50',1,1,1,1),
              (51,10,'CI',2,1,'push','completed','success','b','https://github.com/octo/app/actions/runs/51',1,1,1,1);
            INSERT INTO workflow_jobs (id,run_id,name,status,labels,html_url,created_at,updated_at)
              VALUES
              (501,50,'phantom','queued','[]','u',{a501},{a501}),
              (502,50,'waiting','queued','[]','u',{a502},{a502}),
              (503,50,'running','in_progress','[]','u',{a503},{a503}),
              (504,50,'just heard of','queued','[]','u',{a504},{a504}),
              (505,50,'just asked','queued','[]','u',{a505},{a505}),
              (506,51,'orphan','queued','[]','u',{a506},{a506}),
              (507,50,'new','queued','[]','u',{a507},{a507});
            -- 501 was recorded before GridOps kept when GitHub reported a job.
            INSERT INTO workflow_job_sync (job_id,confirmed_at,checked_at)
              VALUES
              (502,{a502},NULL),
              (503,{c503},NULL),
              (504,{c504},NULL),
              (505,{a505},{k505}),
              (506,{a506},NULL),
              (507,{a507},NULL);
            "#,
            a501 = ago(180),
            a502 = ago(120),
            a503 = ago(240),
            c503 = ago(60),
            a504 = ago(60),
            c504 = ago(1),
            a505 = ago(10),
            k505 = ago(1),
            a506 = ago(300),
            a507 = ago(2),
        )))
        .execute(&database)
        .await?;
        let (url, seen) = fake_github(vec![
            (
                "/repos/octo/app/actions/jobs/501".into(),
                github_job(501, 50, 1, "completed", Some("failure")),
            ),
            (
                "/repos/octo/app/actions/jobs/502".into(),
                github_job(502, 50, 1, "queued", None),
            ),
            (
                "/repos/octo/app/actions/jobs/506".into(),
                github_job(506, 51, 1, "completed", Some("cancelled")),
            ),
        ])
        .await?;
        let app = reconciler_with_github(database.clone(), &url)?;

        // The cap holds: two at a time, the oldest queued job first.
        assert_eq!(
            unconfirmed_jobs(&database, now, 2)
                .await?
                .iter()
                .map(|job| job.id)
                .collect::<Vec<_>>(),
            [501, 502]
        );

        let mut tokens = HashMap::from([(1, Some("installation-token".to_owned()))]);
        confirm_jobs(&app, &mut tokens).await?;

        assert_eq!(
            *seen
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            [
                "/repos/octo/app/actions/jobs/501",
                "/repos/octo/app/actions/jobs/502",
                "/repos/octo/app/actions/jobs/503",
                "/repos/octo/app/actions/jobs/506",
            ]
        );
        // GitHub finished the phantom long ago: its real outcome is recorded.
        let (status, conclusion, attempt, confirmed) = job_state(&database, 501).await?;
        assert_eq!(
            (status.as_str(), conclusion.as_deref(), attempt),
            ("completed", Some("failure"), Some(1))
        );
        assert!(confirmed.is_some_and(|at| at >= now));
        // A job GitHub still has queued stays queued, confirmed just now.
        let (status, _, _, confirmed) = job_state(&database, 502).await?;
        assert_eq!(status, "queued");
        assert!(confirmed.is_some_and(|at| at >= now));
        // A job GitHub no longer has can never run.
        let (status, conclusion, _, _) = job_state(&database, 503).await?;
        assert_eq!(
            (status.as_str(), conclusion.as_deref()),
            ("completed", Some("cancelled"))
        );
        let (status, conclusion, _, _) = job_state(&database, 506).await?;
        assert_eq!(
            (status.as_str(), conclusion.as_deref()),
            ("completed", Some("cancelled"))
        );
        // Jobs GitHub reported on, or was asked about, recently, and new
        // jobs, were not asked about.
        for id in [504, 505, 507] {
            assert_eq!(job_state(&database, id).await?.0, "queued");
        }

        // Nothing is asked again before the check age has passed.
        seen.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
        confirm_jobs(&app, &mut tokens).await?;
        assert!(
            seen.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_empty()
        );

        database.close().await;
        Ok(())
    }

    /// Follow-up to #33: an earlier attempt's job finished here when a re-run
    /// appeared has no conclusion until the poll records it, and keeps none
    /// for good if the run is not polled again. The job check asks GitHub
    /// about it after the open jobs, records the real conclusion, and stops
    /// asking once the job has one.
    #[tokio::test]
    async fn the_job_check_records_the_conclusion_of_a_job_closed_by_a_rerun() -> Result<()> {
        let directory_temp = tempfile::Builder::new()
            .prefix("gridops-job-conclusion-test-")
            .tempdir()?;
        let directory = directory_temp.path().to_path_buf();
        let database = connect_database_path(&directory.join("gridops.sqlite")).await?;
        let now = now_millis();
        let ago = |minutes: i64| now - minutes * 60_000;
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            r#"{REPAIR_BASE}
            INSERT INTO runner_pools (id,installation_id,name,scope,image,created_at,updated_at)
              VALUES ('pool-1',1,'linux','organization','runner:latest',1,1);
            INSERT INTO runners (id,pool_id,target_repository_id,name,provider,ci_platform,os,architecture,status,busy,current_job_id,ephemeral,configuration_version,runtime,created_at,updated_at)
              VALUES ('63000000-0000-4000-8000-000000000001','pool-1',10,'linux-1','docker','github','linux','X64','busy',1,703,0,1,'vm',1,1);
            INSERT INTO workflow_runs (id,repository_id,workflow_name,run_number,run_attempt,event,status,conclusion,head_sha,html_url,github_created_at,github_updated_at,created_at,updated_at)
              VALUES (70,10,'CI',1,2,'push','in_progress',NULL,'a','https://github.com/octo/app/actions/runs/70',1,1,1,1);
            INSERT INTO workflow_jobs (id,run_id,name,status,conclusion,runner_name,labels,html_url,completed_at,created_at,updated_at)
              VALUES
              (701,70,'closed by the re-run','completed',NULL,'linux-1','[]','u',{c701},{a701},{c701}),
              (702,70,'queued','queued',NULL,NULL,'[]','u',NULL,{a702},{a702}),
              (703,70,'running','in_progress',NULL,'linux-1','[]','u',NULL,{a703},{a703}),
              (704,70,'concluded','completed','success',NULL,'[]','u',{c701},{a701},{c701}),
              (705,70,'closed long ago','completed',NULL,NULL,'[]','u',{c705},{a705},{c705}),
              (706,70,'just asked','completed',NULL,NULL,'[]','u',{c701},{a701},{c701}),
              (707,70,'deleted','completed',NULL,NULL,'[]','u',{c701},{a707},{c701}),
              (708,70,'just heard of','completed',NULL,NULL,'[]','u',{c701},{a701},{c701});
            INSERT INTO workflow_job_sync (job_id,run_attempt,confirmed_at,checked_at)
              VALUES
              (701,1,{k701},NULL),
              (702,2,{a702},NULL),
              (703,2,{k703},NULL),
              (704,1,{k701},NULL),
              (705,1,{a705},NULL),
              (706,1,{k701},{k706}),
              (707,1,{k701},NULL),
              (708,1,{k708},NULL);
            "#,
            a701 = ago(60),
            c701 = ago(30),
            k701 = ago(40),
            a702 = ago(20),
            a703 = ago(25),
            k703 = ago(10),
            a705 = ago(8 * 24 * 60 + 60),
            c705 = ago(8 * 24 * 60),
            k706 = ago(1),
            a707 = ago(50),
            k708 = ago(1),
        )))
        .execute(&database)
        .await?;
        let mut concluded = github_job(701, 70, 1, "completed", Some("failure"));
        concluded["runner_name"] = json!("linux-1");
        let mut running = github_job(703, 70, 2, "in_progress", None);
        running["runner_name"] = json!("linux-1");
        let (url, seen) = fake_github(vec![
            ("/repos/octo/app/actions/jobs/701".into(), concluded),
            (
                "/repos/octo/app/actions/jobs/702".into(),
                github_job(702, 70, 2, "queued", None),
            ),
            ("/repos/octo/app/actions/jobs/703".into(), running),
        ])
        .await?;
        let app = reconciler_with_github(database.clone(), &url)?;

        // Open jobs come first and share the cap: with room for two, the
        // older closed jobs wait; with room for three, the oldest one fits.
        let ids = |jobs: Vec<UnconfirmedJob>| jobs.iter().map(|job| job.id).collect::<Vec<_>>();
        assert_eq!(ids(unconfirmed_jobs(&database, now, 2).await?), [702, 703]);
        assert_eq!(
            ids(unconfirmed_jobs(&database, now, 3).await?),
            [702, 703, 701]
        );
        assert_eq!(
            ids(unconfirmed_jobs(&database, now, 10).await?),
            [702, 703, 701, 707]
        );

        let mut tokens = HashMap::from([(1, Some("installation-token".to_owned()))]);
        confirm_jobs(&app, &mut tokens).await?;

        assert_eq!(
            *seen
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            [
                "/repos/octo/app/actions/jobs/702",
                "/repos/octo/app/actions/jobs/703",
                "/repos/octo/app/actions/jobs/701",
                "/repos/octo/app/actions/jobs/707",
            ]
        );
        // GitHub's conclusion is recorded.
        let (status, conclusion, attempt, confirmed) = job_state(&database, 701).await?;
        assert_eq!(
            (status.as_str(), conclusion.as_deref(), attempt),
            ("completed", Some("failure"), Some(1))
        );
        assert!(confirmed.is_some_and(|at| at >= now));
        // The runner that ran the earlier attempt's job is busy with the new
        // attempt's job; hearing how the old one ended does not free it.
        assert_eq!(
            sqlx::query_as::<_, (i64, Option<i64>)>(
                "SELECT busy,current_job_id FROM runners WHERE name='linux-1'"
            )
            .fetch_one(&database)
            .await?,
            (1, Some(703))
        );
        // A job GitHub no longer has gets the conclusion a deleted job gets.
        let (status, conclusion, _, _) = job_state(&database, 707).await?;
        assert_eq!(
            (status.as_str(), conclusion.as_deref()),
            ("completed", Some("cancelled"))
        );
        // A job with a conclusion, one closed before the window, and ones
        // asked about or reported on by GitHub within the check age were not
        // asked about.
        assert_eq!(
            job_state(&database, 704).await?.1.as_deref(),
            Some("success")
        );
        for id in [705, 706, 708] {
            assert_eq!(job_state(&database, id).await?.1, None);
        }

        // Once a job has a conclusion it is not asked about again, even after
        // the check age; the open jobs still are.
        sqlx::query("UPDATE workflow_job_sync SET confirmed_at=?,checked_at=? WHERE job_id IN (701,702,703,707)")
            .bind(ago(10))
            .bind(ago(10))
            .execute(&database)
            .await?;
        seen.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
        confirm_jobs(&app, &mut tokens).await?;
        assert_eq!(
            *seen
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            [
                "/repos/octo/app/actions/jobs/702",
                "/repos/octo/app/actions/jobs/703",
            ]
        );

        database.close().await;
        Ok(())
    }

    /// A phantom queued job kept an idle fleet runner from being released for
    /// queued fleet work, since its repository seemed to have work for its
    /// OS. Once the newer attempt finishes the earlier attempt's job, the
    /// runner is the one released.
    #[tokio::test]
    async fn an_idle_fleet_runner_is_released_once_a_stale_earlier_attempt_is_finished()
    -> Result<()> {
        let directory_temp = tempfile::Builder::new()
            .prefix("gridops-rerun-eviction-test-")
            .tempdir()?;
        let directory = directory_temp.path().to_path_buf();
        let database = connect_database_path(&directory.join("gridops.sqlite")).await?;
        sqlx::raw_sql(
            r#"
            INSERT INTO installations (id,account_id,account_login,account_type,target_type,repository_selection,created_at,updated_at)
              VALUES (1,1,'octo-org','Organization','Organization','all',1,1);
            INSERT INTO runner_pools (id,installation_id,name,scope,image,created_at,updated_at)
              VALUES ('pool-1',1,'linux','organization','runner:latest',1,1);
            INSERT INTO repositories (id,installation_id,owner,name,full_name,private,default_branch,html_url,last_synced_at,created_at,updated_at)
              VALUES (7,1,'octo-org','app','octo-org/app',0,'main','https://github.com/octo-org/app',1,1,1);
            INSERT INTO pool_execution_profiles (id,pool_id,name,runtime_kind,execution_os,architecture,mode,image,cpu_millis,memory_mib,disk_bytes,created_at,updated_at)
              VALUES ('40000000-0000-4000-8000-000000000001','pool-1','linux','docker','linux','x64','ephemeral','runner:latest',2000,2048,0,1,1);
            INSERT INTO fleet_ci_targets (id,kind,canonical_key,installation_id,repository_id)
              VALUES ('30000000-0000-4000-8000-000000000001','github_repository','github:repository:1:7',1,7);
            INSERT INTO profile_ci_targets (profile_id,target_id,enabled)
              VALUES ('40000000-0000-4000-8000-000000000001','30000000-0000-4000-8000-000000000001',1);
            INSERT INTO runners (id,pool_id,target_repository_id,name,provider,ci_platform,os,architecture,status,busy,ephemeral,configuration_version,runtime,created_at,updated_at)
              VALUES ('62000000-0000-4000-8000-000000000001','pool-1',7,'linux-1','docker','github','linux','X64','online',0,1,1,'vm',1,1);
            INSERT INTO fleet_operations (id,principal_kind,principal_scope,kind,idempotency_key,request_hash,status,created_at,updated_at)
              VALUES
              ('62000000-0000-4000-8000-000000000001','reconciler','controller:reconciler','submit_workload','runner:62000000-0000-4000-8000-000000000001','hash','succeeded',1,1),
              ('62000000-0000-4000-8000-000000000002','reconciler','controller:reconciler','submit_workload','runner:62000000-0000-4000-8000-000000000002','hash','queued',1,1);
            INSERT INTO workload_intents (id,workload_id,generation,kind,pool_id,profile_id,target_id,agent_run_id,expected_profile_revision,status,created_at,updated_at)
              VALUES
              ('62000000-0000-4000-8000-000000000001','62000000-0000-4000-8000-000000000001',1,'ci_runner','pool-1','40000000-0000-4000-8000-000000000001','30000000-0000-4000-8000-000000000001',NULL,1,'admitted',1,1),
              ('62000000-0000-4000-8000-000000000002','62000000-0000-4000-8000-000000000002',1,'ci_runner','pool-1','40000000-0000-4000-8000-000000000001','30000000-0000-4000-8000-000000000001',NULL,1,'queued',1,1);
            INSERT INTO workflow_runs (id,repository_id,workflow_name,run_number,run_attempt,event,status,head_sha,html_url,github_created_at,github_updated_at,created_at,updated_at)
              VALUES (60,7,'CI',3,1,'push','in_progress','abc','https://github.com/octo-org/app/actions/runs/60',1,1,1,1);
            INSERT INTO workflow_jobs (id,run_id,name,status,labels,html_url,created_at,updated_at)
              VALUES (601,60,'build','queued','["self-hosted","linux"]','https://github.com/octo-org/app/actions/runs/60/job/601',1,1);
            INSERT INTO workflow_job_sync (job_id,run_attempt,confirmed_at) VALUES (601,1,1);
            "#,
        )
        .execute(&database)
        .await?;
        let now = now_millis();
        // The attempt-1 job, still listed as queued, holds the runner.
        assert_eq!(
            idle_fleet_runner_to_evict(&database, "pool-1", now).await?,
            None
        );

        // The poll sees attempt 2 of the run.
        let mut transaction = database.begin().await?;
        upsert_workflow_run(
            &mut transaction,
            7,
            GitHubWorkflowRun {
                id: 60,
                workflow_id: Some(3),
                name: Some("CI".into()),
                display_title: None,
                run_number: 3,
                run_attempt: 2,
                event: "push".into(),
                status: "in_progress".into(),
                conclusion: None,
                head_branch: Some("main".into()),
                head_sha: "abc".into(),
                actor: None,
                html_url: "https://github.com/octo-org/app/actions/runs/60".into(),
                run_started_at: Some("2026-11-01T15:00:00Z".into()),
                created_at: "2026-11-01T14:00:00Z".into(),
                updated_at: "2026-11-01T15:00:00Z".into(),
            },
            now,
        )
        .await?;
        transaction.commit().await?;

        assert_eq!(job_state(&database, 601).await?.0, "completed");
        assert_eq!(
            idle_fleet_runner_to_evict(&database, "pool-1", now)
                .await?
                .as_deref(),
            Some("62000000-0000-4000-8000-000000000001")
        );

        database.close().await;
        Ok(())
    }

    /// #402: a pass can have loaded a pool before its delete request. Nothing
    /// it stores afterwards takes the pool out of `deleting`, which would put
    /// a half-deleted pool back to work.
    #[tokio::test]
    async fn a_pass_that_loaded_a_pool_before_its_deletion_leaves_it_deleting() -> Result<()> {
        let directory_temp = tempfile::Builder::new()
            .prefix("gridops-reconciler-deleting-test-")
            .tempdir()?;
        let database = connect_database_path(&directory_temp.path().join("gridops.sqlite")).await?;
        seed_macos_pool(&database, 0, false).await?;
        let loaded = load_pools(&database).await?.remove(0);
        let view = ManagerView {
            container_states: HashMap::new(),
            exit_reasons: HashMap::new(),
            unavailable_providers: HashSet::from(["docker".to_owned()]),
            provider_errors: HashMap::new(),
        };
        let mut states = Vec::new();
        for write in ["finish", "provider unavailable", "deferred", "failed"] {
            // Each write is judged on its own.
            sqlx::query("UPDATE runner_pools SET paused=1,state='deleting' WHERE id='pool-1'")
                .execute(&database)
                .await?;
            match write {
                "finish" => finish_pool_pass(&database, &loaded.id, "active").await?,
                "provider unavailable" => {
                    show_provider_unavailable(&database, &view, &loaded).await?;
                }
                "deferred" => defer_pool_capacity(&database, &loaded, None, None).await?,
                _ => record_provision_failure(&database, &loaded).await?,
            }
            let state: String =
                sqlx::query_scalar("SELECT state FROM runner_pools WHERE id='pool-1'")
                    .fetch_one(&database)
                    .await?;
            states.push((write, state));
        }
        assert_eq!(
            states,
            ["finish", "provider unavailable", "deferred", "failed"]
                .map(|write| (write, "deleting".to_owned()))
        );
        database.close().await;
        directory_temp.close()?;
        Ok(())
    }
}
