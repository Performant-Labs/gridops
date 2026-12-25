use crate::fleet::targets::{RunKey, StartedFor};
use sqlx::Row as _;
use sqlx::SqlitePool;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RepositoryCapacity {
    pub repository_id: i64,
    pub installation_id: i64,
    pub owner: String,
    pub name: String,
    pub queued: i64,
    pub active: i64,
    pub busy: i64,
    /// Queued jobs that count as prioritised; see [`QueuedJob::prioritised`].
    pub prioritised: i64,
    /// When the oldest of those jobs was queued.
    pub prioritised_since: Option<i64>,
}

impl RepositoryCapacity {
    /// When this repository's oldest prioritised job was queued, if it has
    /// more prioritised jobs than runners waiting to take them.
    pub fn unmet_priority(&self, factor: i64) -> Option<i64> {
        (self.prioritised.saturating_mul(factor) > self.active.saturating_sub(self.busy))
            .then_some(self.prioritised_since)
            .flatten()
    }
}

/// A queued job the pool would run.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct QueuedJob {
    pub repository_id: i64,
    /// What the job asks a pool for: its labels, with its run's own label
    /// (#409) replaced by the pool label in it.
    pub labels: Vec<String>,
    /// Its run's own label, when it asks for a runner registered for its run
    /// only. A plain runner can't take the job then.
    pub run_label: Option<String>,
    pub queued_at: i64,
    /// Its repository is prioritised in the pool, or it has waited longer than
    /// the pool's priority window, so a busy prioritised repository can't
    /// starve the others.
    pub prioritised: bool,
}

/// Whether a queued job counts as prioritised in the pool. Binds the pool id,
/// the current time and the pool id again.
macro_rules! prioritised_job {
    () => {
        "(EXISTS (SELECT 1 FROM runner_pool_priority_repositories flagged
    WHERE flagged.pool_id=? AND flagged.repository_id=wr.repository_id)
  OR wj.created_at <= ? - 60000*COALESCE(
    (SELECT wait_minutes FROM runner_pool_priorities WHERE pool_id=?),10))"
    };
}

/// The platforms a pool's runners run on, one `os,arch,eligible` row each:
/// the built-in host's (Docker is Linux on the host's architecture, Tart is
/// macOS on arm64) unless the pool runs on machines only, then each enabled
/// fleet platform. `eligible` says whether the platform can take new work
/// now: the built-in host's always can; a fleet platform can when a machine
/// its profile selects could take its next runner
/// ([`crate::fleet_platform_eligible!`], #316). Correlated on the pool as
/// `candidate`; binds the built-in host's architecture label
/// ([`runner_arch_label`]), then [`platform_eligibility`]'s heartbeat cutoff
/// and now. Queue ownership and [`pool_platform_labels`] both read this, so a
/// label counts as offered exactly when some pool could run it.
#[macro_export]
macro_rules! pool_platforms {
    () => {
        concat!(
            "
                -- The built-in host's runners, unless the pool runs on machines only.
                SELECT CASE lower(CAST(provider.value AS TEXT)) WHEN 'tart' THEN 'macos' ELSE 'linux' END AS os,
                  CASE lower(CAST(provider.value AS TEXT)) WHEN 'tart' THEN 'arm64' ELSE lower(?) END AS arch,
                  1 AS eligible
                FROM json_each(candidate.providers) provider
                WHERE lower(CAST(provider.value AS TEXT)) IN ('docker','tart')
                  AND NOT EXISTS (SELECT 1 FROM pool_execution_profiles machines_only
                    WHERE machines_only.pool_id=candidate.id AND machines_only.enabled=1
                      AND machines_only.archived_at IS NULL AND machines_only.placement='machines')
                UNION ALL
                -- Each fleet platform the pool runs on.
                SELECT profile.execution_os,profile.architecture,",
            $crate::fleet_platform_eligible!("profile.id"),
            " FROM pool_execution_profiles profile
                WHERE profile.pool_id=candidate.id AND profile.enabled=1 AND profile.archived_at IS NULL
              "
        )
    };
}

/// The binds of [`pool_platforms!`] after the architecture label: the
/// heartbeat cutoff and now, as `fleet::targets` binds them for its machine
/// checks.
pub fn platform_eligibility() -> (i64, i64) {
    let now = crate::now_millis();
    (now - 45_000, now)
}

/// Whether the `platform` row of [`pool_platforms!`] runs GitHub job `wj`'s
/// labels in pool `candidate`. The label of the job's own run (#409) is matched
/// by the pool label in it. Binds nothing.
#[macro_export]
macro_rules! github_platform_runs_job {
    () => {
        concat!(
            r#"NOT EXISTS (
                SELECT 1 FROM (
                  SELECT CASE WHEN "#,
            $crate::own_run_label!("wj", "CAST(asked.value AS TEXT)"),
            r#"
                    THEN lower(substr(CAST(asked.value AS TEXT),1,length(CAST(asked.value AS TEXT))-length('--run-'||wj.run_id)))
                    ELSE lower(CAST(asked.value AS TEXT)) END AS label
                  FROM json_each(wj.labels) asked
                ) requested
                WHERE NOT (
                  requested.label='self-hosted' OR
                  (requested.label NOT IN ('linux','macos','windows','x64','arm64','arm','x86')
                    AND NOT (EXISTS (SELECT 1 FROM runner_pool_exclusive_labels exclusive WHERE exclusive.pool_id=candidate.id) AND requested.label IN ('self-hosted-linux','self-hosted-macos')) AND EXISTS (
                    SELECT 1 FROM json_each(candidate.labels) assigned
                    WHERE lower(CAST(assigned.value AS TEXT))=requested.label
                  )) OR
                  requested.label IN (platform.os,platform.arch) OR
                  -- Every Linux and macOS runner takes its platform label, configured or not,
                  -- unless its pool is exclusive (#134).
                  (NOT EXISTS (SELECT 1 FROM runner_pool_exclusive_labels exclusive WHERE exclusive.pool_id=candidate.id) AND requested.label='self-hosted-linux' AND platform.os='linux') OR
                  (NOT EXISTS (SELECT 1 FROM runner_pool_exclusive_labels exclusive WHERE exclusive.pool_id=candidate.id) AND requested.label='self-hosted-macos' AND platform.os='macos')
                )
              )"#
        )
    };
}

/// SQL: the pool of `runners` row `$runner` runs the labels of the job `wj` on
/// the runner's own system, as it would for that job's queue ownership
/// ([`github_platform_runs_job!`], the one label matcher): a job that asks only
/// for a label no platform of the pool has, such as a GitHub-hosted one, is not
/// one the runner could take. A job that asks for its own run's label (#409) is
/// matched here like any other of the pool's jobs, so whoever asks about a plain
/// runner has to leave those out ([`own_run_label!`](crate::own_run_label)).
/// Whether a machine could start a runner now does
/// not matter here, since the runner exists. Binds, in this order, the
/// architecture label ([`runner_arch_label`]), then [`platform_eligibility`]'s
/// heartbeat cutoff and now: [`pool_platforms!`] needs them.
#[macro_export]
macro_rules! pool_runs_job_on_runners_system {
    ($runner:literal) => {
        concat!(
            "EXISTS (SELECT 1 FROM runner_pools candidate WHERE candidate.id=",
            $runner,
            ".pool_id AND EXISTS (SELECT 1 FROM (",
            $crate::pool_platforms!(),
            ") platform WHERE platform.os=lower(",
            $runner,
            ".os) AND ",
            $crate::github_platform_runs_job!(),
            "))"
        )
    };
}

/// SQL: how many queued jobs `runner_pools` row `$pool` has room for: its maximum
/// less its busy runners, counted as the reconciler counts them, and less the
/// places that take no job, those of runners out of sight
/// ([`runner_out_of_sight!`](crate::runner_out_of_sight)) and of placements that
/// are [`not_coming_back!`](crate::not_coming_back) (#409). A plain job (`$for_a_run`, an SQL
/// condition, is false) loses only those of runners for one run, so that a pool
/// without such runners has the room it always had. A run also loses those of
/// plain runners on a machine that can't clean up
/// ([`on_a_machine_that_only_answers!`](crate::on_a_machine_that_only_answers)):
/// only another runner can take its jobs, and theirs can't make way for it. The same
/// goes for those GitHub has long given no answer about
/// ([`github_gives_no_answer!`](crate::github_gives_no_answer), #434). The
/// placements are read only for a run, or once there has been a runner for one.
/// Binds nothing.
macro_rules! pool_room {
    ($pool:literal, $for_a_run:literal) => {
        pool_room!(@without "runner.busy=1", crate::not_coming_back!(), $pool, $for_a_run)
    };
    (@without $busy:literal, $gone:expr, $pool:literal, $for_a_run:literal) => {
        concat!(
            "(",
            $pool,
            ".max_count-(SELECT COUNT(*) FROM runners runner WHERE runner.pool_id=",
            $pool,
            ".id AND ",
            crate::runner_in_service!("runner"),
            " AND (",
            $busy,
            " OR ((",
            $for_a_run,
            " OR runner.target_run_id IS NOT NULL) AND ",
            crate::runner_out_of_sight!("runner"),
            ") OR (",
            $for_a_run,
            " AND runner.target_run_id IS NULL AND runner.busy=0 AND (",
            crate::on_a_machine_that_only_answers!("runner"),
            " OR ",
            crate::github_gives_no_answer!("runner"),
            "))))-CASE WHEN ",
            $for_a_run,
            " OR EXISTS (SELECT 1 FROM runners once WHERE once.target_run_id IS NOT NULL) THEN ",
            crate::unsettled_without_row!(
                concat!($pool, ".id"),
                concat!(
                    "(",
                    $for_a_run,
                    " OR gone.target_run_id IS NOT NULL) AND ",
                    $gone
                )
            ),
            " ELSE 0 END)"
        )
    };
}

/// SQL: how many places of `runner_pools` row `$pool` are free for a run or can
/// still come free: [`pool_room!`] for a run, but with the places of busy runners,
/// which end, also when the runner's row has left service, however long ago, and
/// only its job keeps it ([`nothing_gives_back!`](crate::nothing_gives_back)). At
/// zero a run that waits here waits for nothing. Binds nothing.
macro_rules! pool_places_to_come {
    ($pool:literal) => {
        pool_room!(@without "0", crate::nothing_gives_back!(), $pool, "1")
    };
}

/// SQL: how many places of `runner_pools` row `$pool` are free: its maximum
/// less all its runners in service, plain and for one run, on every host, and
/// less the runners out of service that nothing has proved gone
/// ([`unsettled_without_row!`](crate::unsettled_without_row)), as admission
/// counts them. Against a plain start (`$for_a_run`, an SQL condition, is
/// false) only those of the latter that were for one run count: a pool without
/// them has the places it always had. A
/// start request that still waits for a machine holds no place against a
/// runner for a run, nor does one that is
/// itself for a run: admission refuses it while the pool is full. Between
/// plain runners such a request counts, as it always has. Binds nothing.
#[macro_export]
macro_rules! pool_places {
    ($pool:literal, $for_a_run:literal) => {
        concat!(
            "(",
            $pool,
            ".max_count-(SELECT COUNT(*) FROM runners held WHERE held.pool_id=",
            $pool,
            ".id AND ",
            $crate::runner_in_service!("held"),
            " AND NOT ((",
            $for_a_run,
            " OR held.target_run_id IS NOT NULL) AND EXISTS (SELECT 1 FROM workload_intents request
                  WHERE request.workload_id=held.id AND request.status='queued')))-",
            $crate::unsettled_without_row!(
                concat!($pool, ".id"),
                concat!($for_a_run, " OR gone.target_run_id IS NOT NULL")
            ),
            ")"
        )
    };
}

/// SQL: pool `$id` may still get a runner: it is not being deleted (#402) and
/// has a free place ([`pool_places!`](crate::pool_places)). Every statement
/// that records a new runner asks this, so that two passes or processes that
/// each saw the last place cannot both take it: `SQLite` runs one write at a
/// time. `$id` is a bind; binds nothing else.
#[macro_export]
macro_rules! pool_takes_a_runner {
    ($id:literal, $for_a_run:literal) => {
        concat!(
            "EXISTS (SELECT 1 FROM runner_pools taking WHERE taking.id=",
            $id,
            " AND taking.state!='deleting' AND ",
            $crate::pool_places!("taking", $for_a_run),
            ">0)"
        )
    };
}

/// A pool's places, for a pass that starts runners; see
/// [`pool_places!`](crate::pool_places). Below zero in a pool that holds more
/// than its maximum: because that was lowered, or because a plain runner nobody
/// could prove gone was replaced.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PoolPlaces {
    /// Free for a plain runner.
    pub plain: i64,
    /// Free for a runner for one run.
    pub for_a_run: i64,
    /// Not free yet, but on their way back: their runners have left, and the
    /// machine has still to prove it.
    pub coming_back: i64,
    /// Held by runners that have left and are
    /// [`not_coming_back!`](crate::not_coming_back): stuck, or kept by a job.
    pub stuck: i64,
    /// Free for a run now or once their runners leave: the maximum less what
    /// holds a place that nothing gives back, stuck, out of sight or idle on a
    /// machine that can't clean up.
    pub to_come: i64,
    /// Start requests for plain runners that wait for a machine.
    pub plain_requests: i64,
}

impl PoolPlaces {
    /// Whether the pool has no free place for a run and is not above its maximum
    /// but for its stuck runners: then a warm runner that leaves brings a place
    /// closer. In a pool above its maximum the runners in excess leave first, and
    /// where no place can come free none leaves for a run.
    #[must_use]
    pub fn full_for_a_run(&self) -> bool {
        self.for_a_run <= 0 && self.for_a_run + self.stuck >= 0 && self.to_come > 0
    }

    /// The places as a start sees them that `withheld` of them are not for: as if the
    /// pool's maximum were that much lower.
    #[must_use]
    pub fn without(self, withheld: i64) -> Self {
        Self {
            plain: self.plain - withheld,
            for_a_run: self.for_a_run - withheld,
            to_come: self.to_come - withheld,
            ..self
        }
    }

    /// Whether a start, for a run or a plain one, may cost a warm runner: the pool
    /// has no place for it and none is on its way back. One place costs one.
    #[must_use]
    pub fn cost_a_warm_runner(&self, for_a_run: bool) -> bool {
        self.full_for_a_run() && self.coming_back == 0 && (for_a_run || self.plain <= 0)
    }

    /// The places, free or on their way back, that are left for plain runners
    /// behind waiting runs that `kept` of them are kept for. Below zero that many
    /// of the plain requests would take a place from a run.
    #[must_use]
    pub fn left_behind_runs(&self, kept: i64) -> i64 {
        self.for_a_run + self.coming_back - kept - self.plain_requests
    }
}

/// The [`PoolPlaces`] of pool `pool_id`: none for one that is gone.
///
/// # Errors
/// The read failed.
pub async fn pool_places<'e, E>(database: E, pool_id: &str) -> Result<PoolPlaces, sqlx::Error>
where
    E: sqlx::SqliteExecutor<'e>,
{
    let places: Option<(i64, i64, i64, i64, i64, i64)> = sqlx::query_as(concat!(
        "SELECT ",
        crate::pool_places!("pool", "0"),
        ",",
        crate::pool_places!("pool", "1"),
        ",",
        crate::unsettled_without_row!("pool.id", concat!("NOT ", crate::not_coming_back!())),
        ",",
        crate::unsettled_without_row!("pool.id", crate::not_coming_back!()),
        ",",
        pool_places_to_come!("pool"),
        ",(SELECT COUNT(*) FROM workload_intents request
             JOIN runners asking ON asking.id=request.workload_id
            WHERE request.status='queued' AND request.pool_id=pool.id
              AND asking.target_run_id IS NULL AND ",
        crate::runner_in_service!("asking"),
        ") FROM runner_pools pool WHERE pool.id=?"
    ))
    .bind(pool_id)
    .fetch_optional(database)
    .await?;
    Ok(places
        .map(
            |(plain, for_a_run, coming_back, stuck, to_come, plain_requests)| PoolPlaces {
                plain,
                for_a_run,
                coming_back,
                stuck,
                to_come,
                plain_requests,
            },
        )
        .unwrap_or_default())
}

/// A pool's room for queued jobs; see [`pool_room!`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct PoolRoom {
    /// For all its jobs together.
    all: i64,
    /// For jobs that ask for a runner of their own run: never more than `all`.
    for_runs: i64,
    /// For the other jobs, which can't take the place of a runner started for a run:
    /// less than `all` only in a pinned pool (#400).
    plain: i64,
}

impl PoolRoom {
    /// For a job that asks for a runner of its own run, or for one that doesn't.
    fn for_a(self, per_run: bool) -> i64 {
        if per_run { self.for_runs } else { self.plain }
    }
}

/// Every pool's room, by pool id; for runs only when `runs_wait`.
async fn pool_rooms(
    database: &SqlitePool,
    runs_wait: bool,
) -> Result<std::collections::HashMap<String, PoolRoom>, sqlx::Error> {
    Ok(sqlx::query_as::<_, (String, i64, i64)>(concat!(
        "SELECT pool.id,",
        pool_room!("pool", "0"),
        ",CASE WHEN ? THEN ",
        pool_room!("pool", "1"),
        " ELSE 0 END FROM runner_pools pool"
    ))
    .bind(runs_wait)
    .fetch_all(database)
    .await?
    .into_iter()
    .map(|(pool, all, for_runs)| {
        (
            pool,
            PoolRoom {
                all,
                for_runs,
                plain: all,
            },
        )
    })
    .collect())
}

/// How many jobs that ask for a runner of their own run pool `pool_id` has room
/// for (#409): with none left, its start requests for runs are served by nothing.
///
/// # Errors
/// The read failed.
pub async fn pool_room_for_runs(database: &SqlitePool, pool_id: &str) -> Result<i64, sqlx::Error> {
    Ok(sqlx::query_scalar(concat!(
        "SELECT ",
        pool_room!("pool", "1"),
        " FROM runner_pools pool WHERE pool.id=?"
    ))
    .bind(pool_id)
    .fetch_optional(database)
    .await?
    .unwrap_or_default())
}

/// SQL: whether the pool `$pool` is first on the machines it shares (#461): its
/// `firstOnSharedMachines`, which every save writes to all its current profiles.
/// The pool loop goes over such pools first, since a request is placed as soon as
/// it is made. Binds nothing.
#[macro_export]
macro_rules! pool_is_first_on_shared_machines {
    ($pool:literal) => {
        concat!(
            "EXISTS (SELECT 1 FROM pool_execution_profiles first WHERE first.pool_id=",
            $pool,
            " AND first.archived_at IS NULL AND json_extract(first.config_json,'$.first_on_shared_machines')=1)"
        )
    };
}

/// SQL: the "Choose first" / "Choose last" tier (#310) of `runner_pools` row
/// `$alias`: 0 for a first-marked pool, 1 for an unmarked one, 2 for a
/// last-marked one. Every query that picks among compatible pools sorts by it
/// first, ascending, before its own tie-break (scope, `created_at`, `id`), so
/// the order is written once. With every pool unmarked it is a constant and
/// each site keeps today's order. Binds nothing.
#[macro_export]
macro_rules! pool_choice_tier {
    ($alias:literal) => {
        concat!(
            "CASE WHEN ",
            $alias,
            ".choose_first THEN 0 WHEN ",
            $alias,
            ".choose_last THEN 2 ELSE 1 END"
        )
    };
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProviderCapacity {
    pub provider: String,
    pub queued: i64,
    pub active: i64,
    pub busy: i64,
}

pub fn runner_arch_label() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        "x86" => "x86",
        "arm" => "arm",
        architecture => architecture,
    }
}

/// The one label every Linux runner carries, whatever its pool configures, so
/// a workflow that asks for `self-hosted-linux` can run on any of them.
pub const LINUX_RUNNER_LABEL: &str = "self-hosted-linux";

/// The same for macOS runners.
pub const MACOS_RUNNER_LABEL: &str = "self-hosted-macos";

pub fn runner_system_labels(provider: &str) -> [&'static str; 3] {
    match provider {
        "tart" => ["self-hosted", "macOS", "ARM64"],
        _ => ["self-hosted", "linux", runner_arch_label()],
    }
}

/// The labels a runner registers with. An `exclusive` pool's runners skip the
/// catch-all [`LINUX_RUNNER_LABEL`] / [`MACOS_RUNNER_LABEL`], so GitHub only
/// hands them jobs that ask for one of the pool's own labels (#134); the
/// catch-all is also dropped from its configured labels.
pub fn effective_runner_labels(
    provider: &str,
    configured: &[String],
    exclusive: bool,
) -> Vec<String> {
    let mut labels = runner_system_labels(provider)
        .into_iter()
        .map(ToOwned::to_owned)
        .collect::<Vec<_>>();
    if !exclusive {
        labels.push(
            if provider == "tart" {
                MACOS_RUNNER_LABEL
            } else {
                LINUX_RUNNER_LABEL
            }
            .to_owned(),
        );
    }
    for label in configured {
        if !is_runner_system_label(label)
            && (!exclusive || !is_catch_all_label(label))
            && !labels
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(label))
        {
            labels.push(label.clone());
        }
    }
    labels
}

/// Whether `label` is one of the catch-all labels every non-exclusive Linux
/// or macOS runner carries.
pub fn is_catch_all_label(label: &str) -> bool {
    label.eq_ignore_ascii_case(LINUX_RUNNER_LABEL) || label.eq_ignore_ascii_case(MACOS_RUNNER_LABEL)
}

pub fn runner_supports_system_label(provider: &str, label: &str) -> bool {
    runner_system_labels(provider)
        .iter()
        .any(|system| system.eq_ignore_ascii_case(label))
}

pub fn compatible_runner_provider(
    providers: &[String],
    requested: &[String],
    configured: &[String],
    exclusive: bool,
) -> Option<String> {
    providers
        .iter()
        .find(|provider| provider_supports_labels(provider, requested, configured, exclusive))
        .cloned()
}

pub fn provider_supports_labels(
    provider: &str,
    requested: &[String],
    configured: &[String],
    exclusive: bool,
) -> bool {
    requested.iter().all(|requested| {
        if requested.eq_ignore_ascii_case("self-hosted") {
            return true;
        }
        if exclusive && is_catch_all_label(requested) {
            return false;
        }
        if requested.eq_ignore_ascii_case(LINUX_RUNNER_LABEL) {
            return provider != "tart";
        }
        if requested.eq_ignore_ascii_case(MACOS_RUNNER_LABEL) {
            return provider == "tart";
        }
        if is_runner_system_label(requested) {
            return runner_supports_system_label(provider, requested);
        }
        configured
            .iter()
            .any(|label| label.eq_ignore_ascii_case(requested))
    })
}

pub fn is_runner_system_label(label: &str) -> bool {
    [
        "self-hosted",
        "linux",
        "macos",
        "windows",
        "x64",
        "arm64",
        "arm",
        "x86",
    ]
    .iter()
    .any(|system| system.eq_ignore_ascii_case(label))
}

pub fn scale_up_target(desired: i64, busy: i64, queued: i64, factor: i64, maximum: i64) -> i64 {
    maximum.min(desired.max(busy.saturating_add(queued.saturating_mul(factor))))
}

/// How many queued jobs this pool owns, GitHub and GitLab alike: the demand
/// the scaler sizes the pool for. See [`queued_job_owners`].
pub async fn assigned_queued_jobs(
    database: &SqlitePool,
    pool_id: &str,
) -> Result<i64, sqlx::Error> {
    let owned = queued_job_owners(database)
        .await?
        .into_iter()
        .filter(|owner| owner.pool_id == pool_id)
        .count();
    Ok(i64::try_from(owned).unwrap_or(i64::MAX))
}

/// Those of [`assigned_queued_jobs`] a plain runner serves: all but the jobs
/// that ask for a runner of their own run (#409), which are in
/// [`PoolDemand::wanted`].
pub async fn plain_queued_jobs(database: &SqlitePool, pool_id: &str) -> Result<i64, sqlx::Error> {
    let owned = queued_job_owners(database)
        .await?
        .into_iter()
        .filter(|owner| owner.pool_id == pool_id && !owner.per_run)
        .count();
    Ok(i64::try_from(owned).unwrap_or(i64::MAX))
}

/// Ids of the queued GitHub jobs this pool owns that a plain runner serves,
/// oldest first; see [`queued_job_owners`]. Jobs that ask for a runner of their
/// own run (#409) are left out, since the repository and provider views built
/// from this place plain runners. So are GitLab jobs: every such view
/// is keyed by GitHub job and repository ids. Fleet placement,
/// which counts them all, reads [`fleet_queued_jobs`].
async fn owned_queued_jobs(database: &SqlitePool, pool_id: &str) -> Result<Vec<i64>, sqlx::Error> {
    Ok(queued_job_owners(database)
        .await?
        .into_iter()
        .filter(|owner| owner.pool_id == pool_id && !owner.per_run)
        .filter_map(KeyedJobOwner::github)
        .map(|owner| owner.job_id)
        .collect())
}

/// Which pool counts a queued job, as the scaler decides it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct QueuedJobOwner {
    pub job_id: i64,
    pub pool_id: String,
    /// Every pool that could run the job had used up its room when the job was
    /// handed out, so it stays with its first candidate until one frees up.
    pub over_capacity: bool,
}

/// The owner of every queued GitHub job that has one, oldest job first. A
/// queued job missing from the result has no unpaused autoscaling pool that
/// serves its repository and can run its labels. This is the ownership the
/// scaler uses ([`queued_job_owners`]); read it rather than matching labels
/// again. GitLab jobs are owned the same way (and use up room ahead of later
/// GitHub jobs) but are not listed here.
pub async fn queued_job_ownership(
    database: &SqlitePool,
) -> Result<Vec<QueuedJobOwner>, sqlx::Error> {
    Ok(queued_job_owners(database)
        .await?
        .into_iter()
        .filter_map(KeyedJobOwner::github)
        .collect())
}

/// A queued job's identity across platforms. GitHub job ids and GitLab job
/// ids are separate id spaces, and a GitLab job id is unique only on its
/// GitLab instance, so a GitLab job is keyed by its instance's `base_url`.
/// One job recorded under two connections of one instance (a project's and
/// its group's) is one key. The derived order (GitHub before GitLab, then the
/// id) breaks ties between jobs queued at the same moment.
#[derive(Clone, Debug, Eq, PartialEq, Hash, PartialOrd, Ord)]
enum QueuedJobKey {
    Github(i64),
    Gitlab { base_url: String, job_id: i64 },
}

/// The pool that counts a queued job of either platform.
struct KeyedJobOwner {
    job: QueuedJobKey,
    pool_id: String,
    over_capacity: bool,
    /// The job's place in the order the pool serves its jobs in.
    turn: Turn,
    /// The job asks for a runner registered for its run only (#409).
    per_run: bool,
}

impl KeyedJobOwner {
    /// The public owner of a GitHub job; `None` for a GitLab job.
    fn github(self) -> Option<QueuedJobOwner> {
        match self.job {
            QueuedJobKey::Github(job_id) => Some(QueuedJobOwner {
                job_id,
                pool_id: self.pool_id,
                over_capacity: self.over_capacity,
            }),
            QueuedJobKey::Gitlab { .. } => None,
        }
    }
}

/// The one pool that counts each queued job, oldest job first. Every view of
/// a pool's queue ([`assigned_queued_jobs`], [`queued_job_assignments`],
/// [`repository_capacities`]) is built from this, so no two of them disagree
/// about who owns a job and no job makes two pools scale.
///
/// A job's candidates are the unpaused autoscaling pools that serve its
/// repository and can run its labels, repository pools first, then the
/// oldest, then by id. The job goes to the first candidate with room left,
/// where a pool's room is `max_count` less its busy runners: an idle or
/// starting runner can take a queued job and the pool can grow to
/// `max_count`, but a busy runner can't. Busy runners are counted as the
/// reconciler counts them: not deleted and in an active status. Jobs are
/// handed out oldest first and each one uses up a unit of its owner's room. If
/// every candidate is full the job stays with the first one, as it did before
/// room was considered, so a queue with nowhere to go looks the same.
///
/// A pool has room for a job only if some platform of it that runs the job
/// can take new work ([`pool_platforms!`]'s `eligible`): its built-in host,
/// or a machine its profile selects that is online, authorized and holds no
/// uncertain placement. Otherwise a pool whose only machine takes no work
/// would look roomy (no busy runners), own every job and scale for none,
/// while the next pool never scaled for them: on 2026-12-10 one uncertain
/// placement on the lossy host stalled every `self-hosted-linux` job this way (#316).
///
/// A pool pinned to certain machines has no more room than they have
/// ([`crate::fleet::targets::pinned_rooms`]): with a maximum above what their
/// budgets hold, or with one of them offline, it would claim jobs that only wait
/// there, while the next pool never scaled for them (#400).
///
/// Owners depend only on the queued jobs, the pools, their busy counts and what
/// each pool's machines can take, and every ordering ends in
/// an id, so the same state always gives the same owners. Since older jobs
/// claim room first, a newly queued job never moves an older one; a pool near
/// its limit only gains or loses jobs when its own busy count, the queue, a
/// pool's settings or its machines' eligibility change, and a pinned one also when
/// another pool's runner comes to its machines or a finished runner's allocation
/// there is released. A machine that goes
/// offline, loses its authority or gets an uncertain placement moves the jobs
/// only its pool could take to the next pool, and they come back when it can
/// take new work again.
///
/// Pending GitLab jobs are owned by the same rule, in the same ordered list
/// (see [`queued_job_candidates`]), so they take room in a pool they share
/// with GitHub jobs. [`assigned_queued_jobs`] counts them for the scaler and
/// [`fleet_queued_jobs`] lists them for fleet placement (#181); every other
/// view lists GitHub jobs only.
///
/// "Oldest first" is a pool's order unless its per-run setting is on and a
/// per-run job waits for it (#409): then it is [`Turn`]'s, in which a merge
/// queue run may go before an older one. [`pool_demand`] starts runners in the
/// same order, so the two never disagree about a pool's last place.
async fn queued_job_owners(database: &SqlitePool) -> Result<Vec<KeyedJobOwner>, sqlx::Error> {
    let candidates = queued_job_candidates(database, false).await?;
    Ok(assign_queued_jobs(offers(
        candidates
            .iter()
            .filter(|candidate| candidate.standing.scaler_counts()),
    )))
}

/// What a pool that serves a job's repository and can run its labels does
/// about the job. This is the one rule every view of the queue (the scaler,
/// the Overview, the Queued jobs list and a run's page) uses, so none of them
/// can disagree about whether a pool will run a job.
///
/// It follows what the reconciler does with the pool:
///
/// - `Paused`: the reconciler keeps no runner for it (its desired count is
///   zero), so it runs nothing.
/// - `Manual`: autoscaling is off. The reconciler keeps the pool at its
///   desired count and never scales it for the queue (`maybe_scale_up` and
///   `maybe_scale_down` return early, and the `workflow_job` webhook skips
///   it), so nothing starts a runner for the job. GitHub can still give the
///   job to one of the pool's own runners when one is free.
/// - `CircuitOpen`: an autoscaling pool whose provisioning circuit is open; it
///   starts no runner until it is retried.
/// - `Scales`: an autoscaling pool that will start or free a runner for it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PoolStanding {
    Paused,
    Manual,
    CircuitOpen,
    Scales,
}

impl PoolStanding {
    /// A paused pool is paused whatever its mode; a manual pool never scales,
    /// whether or not its circuit is open.
    pub fn of(paused: bool, autoscaling_enabled: bool, circuit_open: bool) -> Self {
        if paused {
            Self::Paused
        } else if !autoscaling_enabled {
            Self::Manual
        } else if circuit_open {
            Self::CircuitOpen
        } else {
            Self::Scales
        }
    }

    /// Whether the scaler counts the job for this pool. It does so whatever
    /// the circuit, since the circuit only holds back the start.
    fn scaler_counts(self) -> bool {
        matches!(self, Self::Scales | Self::CircuitOpen)
    }
}

/// Which pool a job waiting to start is shown under.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WaitingJobOwner {
    /// An autoscaling pool will start or free a runner for it.
    Scaling(QueuedJobOwner),
    /// No autoscaling pool can start a runner for it, but this manual-mode
    /// pool can run it: it waits for one of the pool's own runners to be free,
    /// and nothing starts one for it.
    Manual { job_id: i64, pool_id: String },
}

impl WaitingJobOwner {
    pub fn job_id(&self) -> i64 {
        match self {
            Self::Scaling(owner) => owner.job_id,
            Self::Manual { job_id, .. } => *job_id,
        }
    }

    pub fn pool_id(&self) -> &str {
        match self {
            Self::Scaling(owner) => &owner.pool_id,
            Self::Manual { pool_id, .. } => pool_id,
        }
    }
}

/// A job waiting to start and every pool that serves its repository and can
/// run its labels.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WaitingJobPools {
    pub job_id: i64,
    /// The pool it is shown under; `None` when no pool will run it (every
    /// matching pool is paused or has an open circuit).
    pub owner: Option<WaitingJobOwner>,
    /// Every matching pool in the order ownership prefers them, with what it
    /// does about the job.
    pub matching: Vec<(String, PoolStanding)>,
}

/// Every job waiting to start that some pool matches, oldest first, with the
/// pool it is shown under: this is the ownership for showing the queue to
/// people. It differs from the scaler's ([`queued_job_ownership`]) in that
/// jobs GitHub lists as `waiting`, `pending` or `requested` count as well as
/// `queued` ones, so the Overview counts the same statuses as the run list,
/// and a pool whose provisioning circuit is open is passed over, since it
/// can't start a runner until it is retried. The pools that did the scaling
/// are not changed by either difference.
///
/// A job goes to an autoscaling pool ([`PoolStanding::Scales`]) as the scaler
/// hands jobs out. With none, it goes to the first matching manual-mode pool
/// ([`PoolStanding::Manual`]): it matches that pool's labels, but nothing
/// starts a runner for it. A job missing from the result, or with no owner,
/// has no pool that will run it: none has its labels, or every one that does
/// is paused or has an open circuit.
///
/// GitLab jobs waiting to start (`pending`, and for display `created`,
/// `waiting_for_resource` and `preparing`) take room as GitHub jobs do, so a
/// GitHub job behind them is shown under the pool that will run it, but they
/// are not listed.
pub async fn waiting_job_pools(database: &SqlitePool) -> Result<Vec<WaitingJobPools>, sqlx::Error> {
    Ok(waiting_owners(database).await?.0)
}

/// A GitLab job waiting for a runner, as the fleet health page queues it
/// with the GitHub jobs (#253): one per GitLab instance and job id however
/// many connections recorded it, `pending` as the furthest along of its rows
/// (the scaler's demand; a `created` job waits for earlier stages, and a
/// running one has its runner).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WaitingGitlabJob {
    pub base_url: String,
    pub job_id: i64,
    /// When the job was first recorded.
    pub queued_at: i64,
    /// The stored category of any of its rows; `None` until classified.
    pub category: Option<String>,
    pub job_name: Option<String>,
    pub project_path: Option<String>,
    /// The pool it is shown under, by [`waiting_job_pools`]' rule: an
    /// autoscaling pool that will start or free a runner for it, else the
    /// first matching manual-mode pool; `None` when no pool will run it.
    pub owner: Option<WaitingGitlabOwner>,
}

/// The pool a waiting GitLab job is shown under.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WaitingGitlabOwner {
    pub pool_id: String,
    /// Only a manual-mode pool can run it: nothing starts a runner for it.
    pub manual: bool,
}

/// Every GitLab job waiting for a runner ([`WaitingGitlabJob`]), oldest
/// first, with the pool it is shown under. Two reads, both on the partial
/// index `gitlab_jobs_active_created_idx` (its `IN` list verbatim), so only
/// active jobs are ever read: the pending jobs themselves, and the ownership
/// [`waiting_job_pools`] computes for the GitHub jobs, in which GitLab jobs
/// already take their room.
///
/// # Errors
/// A read failed.
pub async fn waiting_gitlab_jobs(
    database: &SqlitePool,
) -> Result<Vec<WaitingGitlabJob>, sqlx::Error> {
    let rows = sqlx::query(
        r#"SELECT connection.base_url,gj.job_id,MIN(gj.created_at) AS queued_at,
              MAX(CASE gj.status WHEN 'running' THEN 2 WHEN 'pending' THEN 1 ELSE 0 END) AS tier,
              MAX(gj.category) AS category,MAX(gj.job_name) AS job_name,
              MAX(gj.project_path) AS project_path
            FROM gitlab_jobs gj
            JOIN gitlab_connections connection ON connection.id=gj.connection_id
            WHERE gj.status IN ('created','waiting_for_resource','preparing','pending','running')
            GROUP BY connection.base_url,gj.job_id
            HAVING tier=1
            ORDER BY queued_at,connection.base_url,gj.job_id"#,
    )
    .fetch_all(database)
    .await?;
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let mut owners = waiting_owners(database).await?.1;
    Ok(rows
        .iter()
        .map(|row| {
            let base_url: String = row.get("base_url");
            let job_id: i64 = row.get("job_id");
            WaitingGitlabJob {
                owner: owners.remove(&(base_url.clone(), job_id)),
                base_url,
                job_id,
                queued_at: row.get("queued_at"),
                category: row.get("category"),
                job_name: row.get("job_name"),
                project_path: row.get("project_path"),
            }
        })
        .collect())
}

/// The GitLab jobs' owners in [`waiting_owners`], by instance and job id.
type GitlabOwners = std::collections::HashMap<(String, i64), WaitingGitlabOwner>;

/// [`waiting_job_pools`], and the pool each waiting GitLab job is shown
/// under by the same rule, from one ownership computation.
async fn waiting_owners(
    database: &SqlitePool,
) -> Result<(Vec<WaitingJobPools>, GitlabOwners), sqlx::Error> {
    let candidates = queued_job_candidates(database, true).await?;
    let mut owners = assign_queued_jobs(offers(
        candidates
            .iter()
            .filter(|candidate| candidate.standing == PoolStanding::Scales),
    ))
    .into_iter()
    .map(|owner| (owner.job.clone(), owner))
    .collect::<std::collections::HashMap<_, _>>();
    let mut jobs = Vec::<WaitingJobPools>::new();
    let mut gitlab = GitlabOwners::new();
    for candidate in candidates {
        // GitLab jobs took their room above; the list itself is GitHub's,
        // and their owners are kept apart (#253).
        let job_id = match candidate.job {
            QueuedJobKey::Github(job_id) => job_id,
            QueuedJobKey::Gitlab { base_url, job_id } => {
                let key = (base_url, job_id);
                if let Some(owner) = owners.remove(&QueuedJobKey::Gitlab {
                    base_url: key.0.clone(),
                    job_id,
                }) {
                    gitlab.insert(
                        key,
                        WaitingGitlabOwner {
                            pool_id: owner.pool_id,
                            manual: false,
                        },
                    );
                } else if candidate.standing == PoolStanding::Manual {
                    gitlab.entry(key).or_insert(WaitingGitlabOwner {
                        pool_id: candidate.pool,
                        manual: true,
                    });
                }
                continue;
            }
        };
        if jobs.last().is_none_or(|last| last.job_id != job_id) {
            jobs.push(WaitingJobPools {
                job_id,
                owner: owners
                    .remove(&candidate.job)
                    .and_then(KeyedJobOwner::github)
                    .map(WaitingJobOwner::Scaling),
                matching: Vec::new(),
            });
        }
        let Some(job) = jobs.last_mut() else { continue };
        if job.owner.is_none() && candidate.standing == PoolStanding::Manual {
            job.owner = Some(WaitingJobOwner::Manual {
                job_id,
                pool_id: candidate.pool.clone(),
            });
        }
        job.matching.push((candidate.pool, candidate.standing));
    }
    Ok((jobs, gitlab))
}

/// The autoscaling owner of every job waiting to start that has one; see
/// [`waiting_job_pools`], whose `Scaling` owners these are. A job with no
/// entry has no pool that will start a runner for it: none has its labels, or
/// every one that does is paused, has autoscaling off or has an open circuit.
pub async fn waiting_job_ownership(
    database: &SqlitePool,
) -> Result<Vec<QueuedJobOwner>, sqlx::Error> {
    Ok(waiting_job_pools(database)
        .await?
        .into_iter()
        .filter_map(|job| match job.owner {
            Some(WaitingJobOwner::Scaling(owner)) => Some(owner),
            _ => None,
        })
        .collect())
}

/// A pool that could run a queued job, with the room it has left.
struct QueuedJobCandidate {
    job: QueuedJobKey,
    /// When the job was queued: the list is ordered by it first.
    queued_at: i64,
    pool: String,
    /// Filled in by [`queued_job_candidates`] once it has every candidate.
    room: PoolRoom,
    /// In a pinned pool of which only some platforms run the job: which, and the
    /// room on their machines (#400). Filled in with `room`.
    on_platforms: Option<(Vec<bool>, PoolRoom)>,
    /// The pool's room under its maximum, when it is pinned to machines (#400): what
    /// [`room`](Self::room) would be if they were never full.
    under_maximum: Option<PoolRoom>,
    /// The runners without a job that a pinned pool started for a run. `room` counts
    /// them, but only their own run's jobs can use them (#400).
    started: std::sync::Arc<[StartedFor]>,
    /// Some platform of the pool that runs the job can take new work now
    /// (see [`pool_platforms!`]). A pool with none has no room for the job.
    eligible: bool,
    standing: PoolStanding,
    /// What only a GitHub job has.
    github: Option<GithubCandidate>,
}

/// The GitHub part of a [`QueuedJobCandidate`]: the job's run, for the order
/// runs are served in and for the runners registered for one (#409).
struct GithubCandidate {
    run_id: i64,
    repository_id: i64,
    labels: crate::per_run::RequestedLabels,
    /// GitHub started the run for its merge queue. Read from the run's event,
    /// which GitHub sets, never from its branch: anyone with push access can
    /// make a branch named like the queue's. A run known only from a job so
    /// far has the event `unknown` and is an ordinary run until GitHub's own
    /// word on it arrives.
    merge_queue: bool,
    /// The pool serves runs in [`Turn`]'s order while a per-run job waits.
    per_run_order: bool,
    /// The pool's priority window (`priorityWaitMinutes`).
    window_millis: i64,
    /// The pool's provisioning circuit is open and its next attempt not due.
    circuit_waits: bool,
}

impl GithubCandidate {
    fn from_row(row: &sqlx::sqlite::SqliteRow) -> Self {
        let run_id = row.get("run_id");
        let labels: Vec<String> =
            serde_json::from_str(row.get::<&str, _>("labels")).unwrap_or_default();
        Self {
            run_id,
            repository_id: row.get("repository_id"),
            labels: crate::per_run::requested_labels(&labels, run_id),
            merge_queue: row.get("merge_queue"),
            per_run_order: row.get("per_run_runners"),
            window_millis: row.get::<i64, _>("wait_minutes").saturating_mul(60_000),
            circuit_waits: row.get("circuit_waits"),
        }
    }
}

impl QueuedJobCandidate {
    /// The job asks for a runner registered for its run only.
    fn per_run(&self) -> bool {
        self.github
            .as_ref()
            .is_some_and(|github| github.labels.run_label.is_some())
    }

    /// That run, and the label its runner is registered with.
    fn run(&self) -> Option<RunKey> {
        let github = self.github.as_ref()?;
        let label = github.labels.run_label.as_ref()?;
        Some((github.run_id, label.to_ascii_lowercase()))
    }

    fn from_row(
        job: QueuedJobKey,
        github: Option<GithubCandidate>,
        row: &sqlx::sqlite::SqliteRow,
    ) -> Self {
        Self {
            github,
            job,
            queued_at: row.get::<i64, _>("queued_at"),
            pool: row.get::<String, _>("pool_id"),
            room: PoolRoom::default(),
            on_platforms: None,
            under_maximum: None,
            started: std::sync::Arc::default(),
            eligible: row.get::<bool, _>("eligible"),
            standing: PoolStanding::of(
                row.get::<bool, _>("paused"),
                row.get::<bool, _>("autoscaling_enabled"),
                row.get::<bool, _>("circuit_open"),
            ),
        }
    }
}

/// Every (job, pool) pair where the pool serves the job's repository (for a
/// GitLab job, its connection) and can run its labels, whatever its mode or
/// pause, each job's pools together in the order [`queued_job_owners`]
/// prefers them. GitHub and GitLab jobs form one list, ordered by when they
/// were queued, then GitHub before GitLab, then by job ([`QueuedJobKey`]).
///
/// GitHub jobs are `queued`; with `every_waiting_status`, jobs that are
/// `waiting`, `pending` or `requested` are included as well. GitLab jobs are
/// `pending`; with `every_waiting_status`, `created`, `waiting_for_resource`
/// and `preparing` ones as well (see [`gitlab_job_candidates`]).
async fn queued_job_candidates(
    database: &SqlitePool,
    every_waiting_status: bool,
) -> Result<Vec<QueuedJobCandidate>, sqlx::Error> {
    let mut candidates = github_job_candidates(database, every_waiting_status).await?;
    let gitlab = gitlab_job_candidates(database, every_waiting_status).await?;
    if !gitlab.is_empty() {
        candidates.extend(gitlab);
        // Stable, so each job's pools keep their order and stay together.
        candidates.sort_by(|left, right| {
            left.queued_at
                .cmp(&right.queued_at)
                .then_with(|| left.job.cmp(&right.job))
        });
    }
    if !candidates.is_empty() {
        let runs_wait = candidates.iter().any(QueuedJobCandidate::per_run);
        let rooms = pool_rooms(database, runs_wait).await?;
        // A pinned pool has no more room than its machines have, whatever its
        // maximum (#400).
        let pinned = crate::fleet::targets::pinned_rooms(database).await?;
        let mut found = std::collections::HashMap::<(String, Option<Vec<bool>>), PoolRoom>::new();
        let started = pinned
            .iter()
            .map(|(pool, machines)| (pool, machines.started()))
            .collect::<std::collections::HashMap<_, _>>();
        for candidate in &mut candidates {
            let room = rooms.get(&candidate.pool).copied().unwrap_or_default();
            candidate.room = room;
            let Some(machines) = pinned.get(&candidate.pool) else {
                continue;
            };
            let mut within = |platforms: Option<Vec<bool>>| {
                *found
                    .entry((candidate.pool.clone(), platforms))
                    .or_insert_with_key(|(_, platforms)| {
                        let machines = machines.room(platforms.as_deref());
                        PoolRoom {
                            all: room.all.min(machines.all),
                            for_runs: room.for_runs.min(machines.for_runs),
                            plain: room.plain.min(machines.plain),
                        }
                    })
            };
            candidate.room = within(None);
            candidate.under_maximum = Some(room);
            candidate.started = started.get(&candidate.pool).cloned().unwrap_or_default();
            candidate.on_platforms = candidate
                .github
                .as_ref()
                .and_then(|github| machines.platforms_for(&github.labels.pool_labels))
                .map(|platforms| (platforms.clone(), within(Some(platforms))));
        }
    }
    Ok(candidates)
}

/// [`queued_job_candidates`] for GitHub jobs, ordered as it orders them.
/// `wj.status<>'completed'` changes no result: it lets `SQLite` read the open
/// jobs from their own partial index instead of walking every job's.
///
/// Which pools can run a job depends only on its labels and its repository, and
/// for a label of its own run on the run. Hundreds of waiting jobs share a few such
/// kinds, so the pools are matched once for each kind (#486).
async fn github_job_candidates(
    database: &SqlitePool,
    every_waiting_status: bool,
) -> Result<Vec<QueuedJobCandidate>, sqlx::Error> {
    let (cutoff, now) = platform_eligibility();
    let rows = sqlx::query(concat!(
        r#"WITH job AS MATERIALIZED (
            SELECT wj.id,wj.created_at,wj.run_id,wj.labels,wr.repository_id,wr.event='merge_group' AS merge_queue,
              CASE WHEN instr(lower(wj.labels),'--run-')>0 THEN wj.run_id ELSE 0 END AS own_run
            FROM workflow_jobs wj JOIN workflow_runs wr ON wr.id=wj.run_id
            WHERE wj.status<>'completed' AND (wj.status='queued' OR (? AND wj.status IN ('waiting','pending','requested')))
              AND wr.status!='completed'
          ), kind AS MATERIALIZED (
            SELECT labels,repository_id,own_run,MIN(run_id) AS run_id FROM job GROUP BY labels,repository_id,own_run
          ), served AS MATERIALIZED (
            SELECT wj.labels,wj.repository_id,wj.own_run,candidate.id AS pool_id,
              EXISTS (SELECT 1 FROM ("#,
        pool_platforms!(),
        r#") platform WHERE platform.eligible AND "#,
        github_platform_runs_job!(),
        r#") AS eligible
            FROM kind wj
            JOIN repositories repo ON repo.id=wj.repository_id
            JOIN runner_pools candidate ON (
                EXISTS (SELECT 1 FROM runner_pool_repositories candidate_repo
                  WHERE candidate_repo.pool_id=candidate.id AND candidate_repo.repository_id=repo.id) OR
                candidate.repository_id=repo.id OR
                (candidate.scope='organization' AND candidate.installation_id=repo.installation_id)
              ) AND EXISTS (
                SELECT 1 FROM ("#,
        pool_platforms!(),
        r#") platform
                WHERE "#,
        github_platform_runs_job!(),
        r#"
              )
          )
          SELECT job.id AS job_id,job.created_at AS queued_at,candidate.id AS pool_id,candidate.provision_circuit_open AS circuit_open,
          candidate.paused,candidate.autoscaling_enabled,
          job.run_id,job.labels,job.repository_id,job.merge_queue,candidate.per_run_runners,
          -- With no time set the next attempt is due, as for the reconciler.
          candidate.provision_circuit_open=1 AND COALESCE(candidate.provision_retry_at,0)>unixepoch()*1000 AS circuit_waits,
          COALESCE((SELECT wait_minutes FROM runner_pool_priorities WHERE pool_id=candidate.id),10) AS wait_minutes,
          served.eligible
          FROM job
          JOIN served ON served.labels=job.labels AND served.repository_id=job.repository_id AND served.own_run=job.own_run
          JOIN runner_pools candidate ON candidate.id=served.pool_id
          ORDER BY job.created_at,job.id,"#,
        pool_choice_tier!("candidate"),
        r#",
            CASE WHEN candidate.scope='repository' THEN 0 ELSE 1 END,
            candidate.created_at,candidate.id"#
    ))
    .bind(every_waiting_status)
    .bind(runner_arch_label())
    .bind(cutoff)
    .bind(now)
    .bind(runner_arch_label())
    .bind(cutoff)
    .bind(now)
    .fetch_all(database)
    .await?;
    Ok(rows
        .iter()
        .map(|row| {
            QueuedJobCandidate::from_row(
                QueuedJobKey::Github(row.get("job_id")),
                Some(GithubCandidate::from_row(row)),
                row,
            )
        })
        .collect())
}

/// [`queued_job_candidates`] for GitLab jobs (#148), ordered as it orders
/// them.
///
/// - Only the active statuses are read, with the `IN` list of the partial
///   index `gitlab_jobs_active_created_idx` verbatim, so the scan uses it;
///   `manual`, `scheduled`, `unknown` and finished jobs are never read.
/// - One job recorded under several connections of one GitLab instance (a
///   project connection and its group's) is one job, keyed by the
///   instance's `base_url` and the job id. It was queued when it was first
///   recorded, it carries the tags any of its rows has, and its status is the
///   furthest along of its rows: `running` (#140 has marked its runner busy,
///   which room counts), then `pending`, then the waiting statuses.
/// - Scaler demand is `pending` only; with `every_waiting_status`, `created`,
///   `waiting_for_resource` and `preparing` jobs are included for display.
/// - A job's pools are those linked to any of its connections through
///   `runner_pool_gitlab_connections`, that run on some platform, and whose
///   configured labels include every job tag, ignoring case. GitLab runners
///   are registered with exactly their pool's configured labels, so no
///   system, platform or catch-all label is implied, and an exclusive pool is
///   matched like any other. An untagged job matches only pools that run
///   untagged jobs.
async fn gitlab_job_candidates(
    database: &SqlitePool,
    every_waiting_status: bool,
) -> Result<Vec<QueuedJobCandidate>, sqlx::Error> {
    let (cutoff, now) = platform_eligibility();
    let rows = sqlx::query(concat!(
        r#"WITH job AS (
            SELECT connection.base_url,gj.job_id,MIN(gj.created_at) AS queued_at,
              MAX(CASE gj.status WHEN 'running' THEN 2 WHEN 'pending' THEN 1 ELSE 0 END) AS tier,
              COALESCE(MAX(CASE WHEN gj.tag_list<>'[]' THEN gj.tag_list END),'[]') AS tag_list,
              json_group_array(gj.connection_id) AS connections
            FROM gitlab_jobs gj
            JOIN gitlab_connections connection ON connection.id=gj.connection_id
            WHERE gj.status IN ('created','waiting_for_resource','preparing','pending','running')
            GROUP BY connection.base_url,gj.job_id
          )
          SELECT job.base_url,job.job_id,job.queued_at,candidate.id AS pool_id,candidate.provision_circuit_open AS circuit_open,
          candidate.paused,candidate.autoscaling_enabled,
          EXISTS (SELECT 1 FROM ("#,
        pool_platforms!(),
        r#") platform WHERE platform.eligible) AS eligible
          FROM job
          JOIN runner_pools candidate ON EXISTS (
              SELECT 1 FROM runner_pool_gitlab_connections link
              WHERE link.pool_id=candidate.id
                AND link.connection_id IN (SELECT value FROM json_each(job.connections))
            ) AND EXISTS (SELECT 1 FROM ("#,
        pool_platforms!(),
        r#") platform)
            AND CASE WHEN json_array_length(job.tag_list)=0 THEN candidate.run_untagged=1
              ELSE NOT EXISTS (
                SELECT 1 FROM json_each(job.tag_list) requested
                WHERE NOT EXISTS (
                  SELECT 1 FROM json_each(candidate.labels) assigned
                  WHERE lower(CAST(assigned.value AS TEXT))=lower(CAST(requested.value AS TEXT))
                )
              ) END
          WHERE job.tier=1 OR (? AND job.tier=0)
          ORDER BY job.queued_at,job.base_url,job.job_id,"#,
        pool_choice_tier!("candidate"),
        r#",
            CASE WHEN candidate.scope='repository' THEN 0 ELSE 1 END,
            candidate.created_at,candidate.id"#
    ))
    .bind(runner_arch_label())
    .bind(cutoff)
    .bind(now)
    .bind(runner_arch_label())
    .bind(cutoff)
    .bind(now)
    .bind(every_waiting_status)
    .fetch_all(database)
    .await?;
    Ok(rows
        .iter()
        .map(|row| {
            QueuedJobCandidate::from_row(
                QueuedJobKey::Gitlab {
                    base_url: row.get("base_url"),
                    job_id: row.get("job_id"),
                },
                None,
                row,
            )
        })
        .collect())
}

/// The platform labels each pool offers, by pool id, lowercase, sorted and
/// without repeats: the OS and architecture of each platform it runs on (the
/// same platforms queue ownership matches system labels against), plus
/// [`LINUX_RUNNER_LABEL`] or [`MACOS_RUNNER_LABEL`] for a Linux or macOS
/// platform, unless the pool is exclusive (#134). A pool's configured labels
/// never offer these; a pool with no platform maps to an empty list.
pub async fn pool_platform_labels(
    database: &SqlitePool,
) -> Result<std::collections::HashMap<String, Vec<String>>, sqlx::Error> {
    let (cutoff, now) = platform_eligibility();
    let rows = sqlx::query(concat!(
        r#"SELECT candidate.id AS pool_id,EXISTS (SELECT 1 FROM runner_pool_exclusive_labels exclusive WHERE exclusive.pool_id=candidate.id) AS exclusive,
          (SELECT json_group_array(json_array(platform.os,platform.arch)) FROM ("#,
        pool_platforms!(),
        r#") platform) AS platforms
          FROM runner_pools candidate"#
    ))
    .bind(runner_arch_label())
    .bind(cutoff)
    .bind(now)
    .fetch_all(database)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            let platforms =
                serde_json::from_str::<Vec<(String, String)>>(row.get::<&str, _>("platforms"))
                    .unwrap_or_default();
            let exclusive = row.get::<bool, _>("exclusive");
            let mut labels = platforms
                .into_iter()
                .flat_map(|(os, arch)| {
                    let os = os.to_lowercase();
                    let named = match os.as_str() {
                        "linux" if !exclusive => Some(LINUX_RUNNER_LABEL.to_owned()),
                        "macos" if !exclusive => Some(MACOS_RUNNER_LABEL.to_owned()),
                        _ => None,
                    };
                    [Some(os), Some(arch.to_lowercase()), named]
                })
                .flatten()
                .collect::<Vec<_>>();
            labels.sort();
            labels.dedup();
            (row.get::<String, _>("pool_id"), labels)
        })
        .collect())
}

/// A job's place in the order one pool serves its jobs in, lowest first; jobs
/// with the same turn go as they are listed, oldest first. A pool's own list
/// has either all default turns (today's order, by when each job was queued)
/// or, with its per-run setting on and a per-run job waiting (#409), the order
/// runs are served in:
///
/// 1. merge queue runs, and what has waited past the pool's priority window;
/// 2. the rest;
///
/// and within each by age, then by run. A per-run job is as old as the oldest
/// of its run's jobs that wait for the pool, so a run gets all its runners
/// before a younger run gets one. A plain job counts by its own age: any run's
/// job may take the plain runner started for it. Ages are when a job was first
/// recorded, so a re-run, whose jobs are new, does not go before runs that have
/// waited longer.
#[derive(Clone, Copy, Debug, Default, Eq, Ord, PartialEq, PartialOrd)]
struct Turn {
    tier: u8,
    since: i64,
    run_id: i64,
}

/// One pool that could take one job, for [`assign_queued_jobs`].
struct Offer {
    job: QueuedJobKey,
    pool: String,
    room: PoolRoom,
    /// See [`QueuedJobCandidate::on_platforms`].
    on_platforms: Option<(Vec<bool>, PoolRoom)>,
    /// See [`QueuedJobCandidate::under_maximum`].
    under_maximum: Option<PoolRoom>,
    /// See [`QueuedJobCandidate::started`].
    started: std::sync::Arc<[StartedFor]>,
    eligible: bool,
    turn: Turn,
    /// The run, if the job asks for a runner of its own run.
    run: Option<RunKey>,
}

/// `(job, pool, room, eligible)` of a plain job in today's order.
#[cfg(test)]
impl From<(QueuedJobKey, String, i64, bool)> for Offer {
    fn from((job, pool, room, eligible): (QueuedJobKey, String, i64, bool)) -> Self {
        Self {
            job,
            pool,
            room: PoolRoom {
                all: room,
                for_runs: room,
                plain: room,
            },
            on_platforms: None,
            under_maximum: None,
            started: std::sync::Arc::default(),
            eligible,
            turn: Turn::default(),
            run: None,
        }
    }
}

/// The candidates as offers, each with the job's turn in that pool.
///
/// A pool whose provisioning circuit is open is offered no per-run job while
/// another pool has room for it: an idle runner of the other pool could take a
/// plain job this one owns, but no runner on its way takes a per-run job. Once
/// its wait is over it is a pool like any other, for one attempt: a failure
/// sets the next wait, and the job moves on.
fn offers<'a>(candidates: impl Iterator<Item = &'a QueuedJobCandidate> + Clone) -> Vec<Offer> {
    let now = crate::now_millis();
    let by_run = candidates
        .clone()
        .filter(|candidate| {
            candidate.per_run()
                && candidate
                    .github
                    .as_ref()
                    .is_some_and(|github| github.per_run_order)
        })
        .map(|candidate| candidate.pool.as_str())
        .collect::<std::collections::HashSet<_>>();
    let mut run_since = std::collections::HashMap::<(&str, i64), i64>::new();
    for candidate in candidates.clone() {
        if let Some(github) = &candidate.github {
            run_since
                .entry((candidate.pool.as_str(), github.run_id))
                .and_modify(|since| *since = (*since).min(candidate.queued_at))
                .or_insert(candidate.queued_at);
        }
    }
    candidates
        .map(|candidate| {
            let per_run = candidate.per_run();
            let turn = match &candidate.github {
                Some(github) if by_run.contains(candidate.pool.as_str()) => {
                    let since = run_since
                        .get(&(candidate.pool.as_str(), github.run_id))
                        .copied()
                        .filter(|_| per_run)
                        .unwrap_or(candidate.queued_at);
                    let first = github.merge_queue || since <= now - github.window_millis;
                    Turn {
                        tier: u8::from(!first),
                        since,
                        run_id: github.run_id,
                    }
                }
                _ => Turn::default(),
            };
            Offer {
                job: candidate.job.clone(),
                pool: candidate.pool.clone(),
                room: candidate.room,
                on_platforms: candidate.on_platforms.clone(),
                under_maximum: candidate.under_maximum,
                started: std::sync::Arc::clone(&candidate.started),
                eligible: candidate.eligible
                    && !(per_run
                        && candidate
                            .github
                            .as_ref()
                            .is_some_and(|github| github.circuit_waits)),
                turn,
                run: candidate.run(),
            }
        })
        .collect()
}

/// Gives each job to its first candidate with room; see [`queued_job_owners`].
/// `candidates` holds each job's offers together, jobs oldest first and each
/// job's pools in order. A pool that is
/// not eligible for the job (no platform of it that runs the job can take
/// new work) has no room for it, whatever its room for other jobs.
///
/// A pool keeps the jobs that come first in its own order ([`Turn`]) and passes
/// one on to its next pool when a job with an earlier turn needs the place. In
/// pools that serve the oldest job first no job ever gives up a place, since
/// jobs are placed in that order.
///
/// It keeps no more jobs than it has room for, and of those that ask for a
/// runner of their own run no more than it has room for runs ([`PoolRoom`]). Of the jobs
/// that only some platforms of a pinned pool run, it keeps no more than fit on
/// those platforms' machines (#400). Jobs for different platforms are not added up below
/// the whole pool: two platforms that share a machine beside a third one elsewhere can
/// keep a job too many, which waits.
///
/// A runner without a job that a pinned pool started for a run is room for that run
/// only. Each run uses its own first; the jobs beyond those, and the plain ones, share
/// the room without the runners of the other runs.
///
/// A job for which no pool has room waits in the first pinned pool that could take it
/// but for its full machines, so that a start request there keeps its turn for them.
fn assign_queued_jobs<O: Into<Offer>>(
    candidates: impl IntoIterator<Item = O>,
) -> Vec<KeyedJobOwner> {
    /// A pool a job may go to.
    struct Choice {
        pool: String,
        on_platforms: Option<(Vec<bool>, PoolRoom)>,
        under_maximum: Option<PoolRoom>,
        eligible: bool,
        turn: Turn,
    }
    /// How many of a pool's jobs it keeps: of those only `platforms` run, or of all.
    struct Limit<'a> {
        platforms: Option<&'a Vec<bool>>,
        /// The plain jobs count.
        plain: bool,
        /// The jobs of these runs count.
        runs: std::rc::Rc<std::collections::HashSet<&'a RunKey>>,
        room: i64,
    }
    let mut room =
        std::collections::HashMap::<String, (PoolRoom, std::sync::Arc<[StartedFor]>)>::new();
    let mut jobs = Vec::<(QueuedJobKey, Option<RunKey>, Vec<Choice>)>::new();
    for offer in candidates {
        let Offer {
            job,
            pool,
            room: pool_room,
            on_platforms,
            under_maximum,
            started,
            eligible,
            turn,
            run,
        } = offer.into();
        room.entry(pool.clone()).or_insert((pool_room, started));
        let choice = Choice {
            pool,
            on_platforms,
            under_maximum,
            eligible,
            turn,
        };
        match jobs.last_mut() {
            Some((last, _, pools)) if *last == job => pools.push(choice),
            _ => jobs.push((job, run, vec![choice])),
        }
    }
    // The jobs each pool keeps, by turn, and each job's pool, both as indexes.
    let mut kept =
        std::collections::HashMap::<&str, std::collections::BTreeSet<(Turn, usize)>>::new();
    let mut owner = vec![None; jobs.len()];
    let mut next_pool = vec![0; jobs.len()];
    for first in 0..jobs.len() {
        let mut placing = vec![first];
        while let Some(job) = placing.pop() {
            // Only a job the pool can take uses up its room. One left with
            // the first pool because nowhere has room takes none: that pool
            // may be ineligible with room to spare, and its room is kept for
            // the jobs it can run (#316).
            while let Some(choice) = jobs[job].2.get(next_pool[job]) {
                let index = next_pool[job];
                next_pool[job] += 1;
                let (whole, started) = room.get(&choice.pool).cloned().unwrap_or_default();
                let per_run = jobs[job].1.is_some();
                let runs_there =
                    |kept: usize, owner: &[Option<usize>], platforms: Option<&Vec<bool>>| {
                        let on =
                            owner[kept].and_then(|index| jobs[kept].2[index].on_platforms.as_ref());
                        platforms.is_none_or(|limited| {
                            // Every platform that runs the job is one of the limit's.
                            on.is_some_and(|(runs, _)| {
                                runs.iter()
                                    .zip(limited)
                                    .all(|(runs, limited)| *limited || !runs)
                            })
                        })
                    };
                let counts = |kept: usize, owner: &[Option<usize>], limit: &Limit| {
                    let of_its_kind = match &jobs[kept].1 {
                        Some(run) => limit.runs.contains(run),
                        None => limit.plain,
                    };
                    of_its_kind && runs_there(kept, owner, limit.platforms)
                };
                let limits = |keeps: &std::collections::BTreeSet<(Turn, usize)>,
                              owner: &[Option<usize>],
                              platforms,
                              room: PoolRoom| {
                    // Each run's jobs beyond the runners it has waiting there.
                    let mut beyond = std::collections::HashMap::<&RunKey, i64>::new();
                    for (_, kept) in keeps {
                        if let Some(run) = &jobs[*kept].1
                            && runs_there(*kept, owner, platforms)
                        {
                            *beyond.entry(run).or_default() += 1;
                        }
                    }
                    let there = || {
                        started.iter().filter(|runner| {
                            platforms.is_none_or(|limited| {
                                runner
                                    .platforms
                                    .iter()
                                    .zip(limited)
                                    .any(|(its, limited)| *its && *limited)
                            })
                        })
                    };
                    for runner in there() {
                        if let Some(jobs) = beyond.get_mut(&runner.run) {
                            *jobs -= 1;
                        }
                    }
                    beyond.retain(|_, jobs| *jobs > 0);
                    // The runners of the other runs are room for none of these jobs.
                    let others = there()
                        .filter(|runner| !beyond.contains_key(&runner.run))
                        .count();
                    let others = i64::try_from(others).unwrap_or(i64::MAX);
                    let runs = std::rc::Rc::new(beyond.into_keys().collect());
                    [
                        (true, std::rc::Rc::clone(&runs), room.all - others),
                        (false, runs, room.for_runs - others),
                        (true, std::rc::Rc::default(), room.plain),
                    ]
                    .map(|(plain, runs, room)| Limit {
                        platforms,
                        plain,
                        runs,
                        room,
                    })
                };
                let own = choice
                    .on_platforms
                    .as_ref()
                    .map_or(whole, |(_, room)| *room);
                if !choice.eligible || [whole, own].iter().any(|room| room.for_a(per_run) <= 0) {
                    continue;
                }
                let keeps = kept.entry(&choice.pool).or_default();
                keeps.insert((choice.turn, job));
                owner[job] = Some(index);
                // One job that counts for every limit that is passed gives up its
                // place. The new one always does, so there is such a job.
                while owner[job].is_some() {
                    let sets = keeps
                        .iter()
                        .filter_map(|(_, kept)| jobs[*kept].2[owner[*kept]?].on_platforms.as_ref())
                        .map(|(platforms, room)| (platforms, *room))
                        .collect::<std::collections::HashMap<_, _>>();
                    let passed = sets
                        .into_iter()
                        .map(|(platforms, room)| (Some(platforms), room))
                        .chain([(None, whole)])
                        .flat_map(|(platforms, room)| limits(keeps, &owner, platforms, room))
                        .filter(|limit| counts(job, &owner, limit))
                        .filter(|limit| {
                            let kept = keeps
                                .iter()
                                .filter(|(_, kept)| counts(*kept, &owner, limit))
                                .count();
                            i64::try_from(kept).unwrap_or(i64::MAX) > limit.room
                        })
                        .collect::<Vec<_>>();
                    if passed.is_empty() {
                        break;
                    }
                    let last = keeps
                        .iter()
                        .rev()
                        .find(|(_, kept)| passed.iter().all(|limit| counts(*kept, &owner, limit)))
                        .copied();
                    let Some(last) = last else { break };
                    keeps.remove(&last);
                    owner[last.1] = None;
                    placing.push(last.1);
                }
                break;
            }
        }
    }
    // No machine has room for these: they wait for one, by turn.
    let mut left = (0..jobs.len())
        .filter(|job| owner[*job].is_none())
        .collect::<Vec<_>>();
    left.sort_by_key(|job| (jobs[*job].2.iter().map(|choice| choice.turn).min(), *job));
    for job in left {
        let (_, run, pools) = &jobs[job];
        owner[job] = pools.iter().position(|choice| {
            let Some(room) = choice.under_maximum.filter(|_| choice.eligible) else {
                return false;
            };
            let keeps = kept.entry(&choice.pool).or_default();
            let runs = keeps
                .iter()
                .filter(|(_, kept)| jobs[*kept].1.is_some())
                .count();
            let below = |kept: usize, room| i64::try_from(kept).unwrap_or(i64::MAX) < room;
            let waits =
                below(keeps.len(), room.all) && (run.is_none() || below(runs, room.for_runs));
            if waits {
                keeps.insert((choice.turn, job));
            }
            waits
        });
    }
    drop(kept);
    jobs.into_iter()
        .zip(owner)
        .filter_map(|((job, run, pools), owner)| {
            let Choice { pool, turn, .. } = pools.into_iter().nth(owner.unwrap_or_default())?;
            Some(KeyedJobOwner {
                job,
                pool_id: pool,
                over_capacity: owner.is_none(),
                turn,
                per_run: run.is_some(),
            })
        })
        .collect()
}

/// The run a runner is registered for, and what it needs to be placed (#409).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RunTarget {
    pub run_id: i64,
    /// The one label the runner gets besides GitHub's system labels.
    pub label: String,
    /// Where the runner is registered when its pool is one of repositories.
    pub repository_id: i64,
    /// What the job asks a pool for; see [`QueuedJob::labels`].
    pub labels: Vec<String>,
}

/// What a new runner is for.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RunnerPurpose {
    /// Any job that asks for the pool's labels.
    Plain,
    /// The jobs of one run.
    Run(RunTarget),
}

/// A pool's queued jobs, set against the runners on the way for them.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PoolDemand {
    /// The runners still to start, in the order the pool serves its jobs.
    pub wanted: Vec<RunnerPurpose>,
    /// The plain jobs of `GitHub` that no idle runner can take, one runner counted for
    /// each, in the order of [`wanted`](Self::wanted). The other plain runners there are
    /// further ones that a `queue_scale_factor` above one asks for (#432).
    pub without_a_runner: Vec<JobWithoutRunner>,
    /// The pool's idle plain runners that may make room for a run: no waiting job
    /// needs them ([`runners_jobs_need`](crate::idle_runner::runners_jobs_need)).
    /// Read only when a run is wanted.
    pub spare_plain: Vec<String>,
    /// Those that stay for a job that is no longer new, as far as is known: `GitHub`
    /// may show one of them offline, or another one listening, and then one may
    /// go. Read only when a run is wanted.
    pub kept_for_older_jobs: Vec<String>,
    /// The pool's start requests that still wait for a machine.
    pub queued_starts: Vec<QueuedStart>,
    /// The runs that wait for the pool's label too, but whose jobs another pool
    /// counts while no platform of this one can take them.
    pub out_of_reach: Vec<RunOutOfReach>,
    /// Start requests of other pools that still wait for a machine there, for no
    /// job their pool counts, of runs this pool counts jobs of. They don't cover
    /// a job this pool has room for: [`wanted`](Self::wanted) has a runner for it.
    /// The run needs one of the two only, and the one a machine takes first stays.
    pub waiting_elsewhere: Vec<RequestElsewhere>,
}

/// A job in [`PoolDemand::without_a_runner`], and what a runner for it needs.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct JobWithoutRunner {
    /// The place of its first runner in [`PoolDemand::wanted`].
    pub at: usize,
    pub repository_id: i64,
    /// What the job asks a pool for; see [`QueuedJob::labels`].
    pub labels: Vec<String>,
}

/// A start request in [`PoolDemand::waiting_elsewhere`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RequestElsewhere {
    pub request: String,
    pub run_id: i64,
    /// In lower case.
    pub label: String,
}

/// A run in [`PoolDemand::out_of_reach`], and where it stands in the order the
/// pool serves its jobs in.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RunOutOfReach {
    pub run: RunTarget,
    /// How many of [`PoolDemand::wanted`] come before it.
    pub after_wanted: usize,
    /// How many of [`PoolDemand::queued_starts`] come before it.
    pub after_starts: usize,
}

/// A start request that still waits for a machine, set against the pool's
/// queued jobs.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct QueuedStart {
    /// The runner it is for.
    pub runner: String,
    /// How many of [`PoolDemand::wanted`] the pool serves before the job this
    /// request is for: all of them when it is for none. The job may be one that
    /// another pool counts by now, while its run still waits here too (#439).
    pub after: usize,
    /// A job waits for this runner. `false` for a pool's own replacement of a
    /// runner that finished, one that no job wants, and the further runners a
    /// `queue_scale_factor` above one asks for besides the job's own (#405).
    pub for_a_job: bool,
}

/// What the jobs pool `pool_id` owns still need, in the order the pool serves
/// them ([`Turn`], the order ownership hands out room in). A plain job needs
/// `factor` runners, as for the scaler. A per-run job needs one, and a run's
/// runners on the way count in whichever pool they are: the pool starts no
/// more than the run is short of over all of them. A start request that only
/// waits for a machine in a pool that no longer counts the job is no such runner
/// ([`PoolDemand::waiting_elsewhere`]). `settled_before` is the end
/// of the grace period of idle runners and newly queued jobs, and `shown` what
/// `GitHub` last showed of the machines' runners.
pub async fn pool_demand(
    database: &SqlitePool,
    pool_id: &str,
    factor: i64,
    settled_before: i64,
    shown: &crate::idle_runner::LastShown,
) -> Result<PoolDemand, sqlx::Error> {
    let candidates = queued_job_candidates(database, false).await?;
    let offers = offers(
        candidates
            .iter()
            .filter(|candidate| candidate.standing.scaler_counts()),
    );
    // The per-run jobs that wait for the pool's label: their turn here, and whether
    // a platform of the pool can take them now.
    let offered = offers
        .iter()
        .filter(|offer| offer.pool == pool_id && offer.run.is_some())
        .map(|offer| (offer.job.clone(), (offer.turn, offer.eligible)))
        .collect::<std::collections::HashMap<_, _>>();
    let mut served_elsewhere = Vec::<(QueuedJobKey, String)>::new();
    let mut owned = assign_queued_jobs(offers)
        .into_iter()
        .filter_map(|mut owner| {
            if owner.pool_id != pool_id {
                if owner.per_run && !owner.over_capacity {
                    served_elsewhere.push((owner.job.clone(), owner.pool_id.clone()));
                }
                (owner.turn, _) = *offered.get(&owner.job)?;
            }
            Some(owner)
        })
        .collect::<Vec<_>>();
    if owned.is_empty() {
        return Ok(PoolDemand {
            queued_starts: manual_starts(database, &candidates, pool_id).await?,
            ..PoolDemand::default()
        });
    }
    // Stable, so jobs with one turn stay oldest first.
    owned.sort_by_key(|owner| owner.turn);

    // Every job once, with its run and label if it asks for its run's.
    let mut jobs = std::collections::HashMap::<&QueuedJobKey, &GithubCandidate>::new();
    let mut waiting = std::collections::HashMap::<(i64, String), i64>::new();
    for candidate in &candidates {
        if let Some(github) = &candidate.github
            && jobs.insert(&candidate.job, github).is_none()
            && let Some(label) = &github.labels.run_label
        {
            *waiting
                .entry((github.run_id, label.to_ascii_lowercase()))
                .or_default() += 1;
        }
    }
    // Per run and label: this pool's runners on the way, and every pool's.
    let mut coming = std::collections::HashMap::<(i64, String), (i64, i64)>::new();
    let mut coming_elsewhere = std::collections::HashMap::<(i64, String, String), i64>::new();
    if !waiting.is_empty() {
        let runs = waiting
            .keys()
            .map(|(run_id, _)| *run_id)
            .collect::<std::collections::BTreeSet<_>>();
        for (run_id, label, pool, runners) in
            sqlx::query_as::<_, (i64, String, String, i64)>(crate::per_run::RUNNERS_ON_THE_WAY)
                .bind(serde_json::to_string(&runs).unwrap_or_else(|_| "[]".into()))
                .fetch_all(database)
                .await?
        {
            let (here, everywhere) = coming.entry((run_id, label.clone())).or_default();
            *everywhere += runners;
            if pool == pool_id {
                *here += runners;
            } else {
                coming_elsewhere.insert((run_id, label, pool), runners);
            }
        }
    }
    let run_key = |owner: &KeyedJobOwner| {
        let github = jobs.get(&owner.job)?;
        Some((
            github.run_id,
            github.labels.run_label.as_ref()?.to_ascii_lowercase(),
        ))
    };
    // Per run and label: the jobs this pool counts, and those of them it has room for.
    let mut owned_by_run = std::collections::HashMap::<(i64, String), (i64, i64)>::new();
    let own = |owner: &&KeyedJobOwner| owner.pool_id == pool_id;
    for owner in owned.iter().filter(own) {
        if let Some(key) = run_key(owner) {
            let (all, with_room) = owned_by_run.entry(key).or_default();
            *all += 1;
            *with_room += i64::from(!owner.over_capacity);
        }
    }
    let mut demand = PoolDemand::default();
    let mut queued_elsewhere = std::collections::HashMap::<(i64, String), i64>::new();
    let mut spare_requests = if coming_elsewhere.is_empty() {
        std::collections::HashMap::new()
    } else {
        let requests = run_requests_elsewhere(database, pool_id).await?;
        for ((run_id, label, _), requests) in &requests {
            *queued_elsewhere
                .entry((*run_id, label.clone()))
                .or_default() += i64::try_from(requests.len()).unwrap_or(i64::MAX);
        }
        let mut served = std::collections::HashMap::<(i64, String, String), i64>::new();
        for (job, pool) in served_elsewhere {
            if let Some(github) = jobs.get(&job)
                && let Some(label) = &github.labels.run_label
            {
                *served
                    .entry((github.run_id, label.to_ascii_lowercase(), pool))
                    .or_default() += 1;
            }
        }
        spare_requests(requests, &coming_elsewhere, &served)
    };
    // Per run and label: how many of its jobs here have a runner on the way.
    let mut covered = std::collections::HashMap::<(i64, String), i64>::new();
    for (key, (owned, with_room)) in owned_by_run {
        let (here, everywhere) = coming.get(&key).copied().unwrap_or_default();
        let jobs = waiting.get(&key).copied().unwrap_or_default();
        let missing = (owned - here).min(jobs - everywhere).max(0);
        // Where the pool has room, a request that only waits in another pool, for
        // no job of that one, covers none either.
        let requests = spare_requests.remove(&key).unwrap_or_default();
        let covering = everywhere - i64::try_from(requests.len()).unwrap_or(i64::MAX);
        let missing = missing.max((with_room - here).min(jobs - covering));
        demand
            .waiting_elsewhere
            .extend(requests.into_iter().map(|request| RequestElsewhere {
                request,
                run_id: key.0,
                label: key.1.clone(),
            }));
        covered.insert(key, owned - missing);
    }

    let mut spare = idle_plain_runners(database, pool_id).await?;
    // The same, with one runner for each job: none of `spare` is missing here.
    let mut one_each = spare.clone();
    let idle = spare
        .iter()
        .filter(|runner| !runner.queued)
        .map(|runner| runner.id.clone())
        .collect::<Vec<_>>();
    let mut queued_for_runs = queued_run_starts(database, pool_id).await?;
    // Per run and label: the requests that wait for a machine, in every pool.
    let mut queued_everywhere = queued_elsewhere;
    for (key, requests) in &queued_for_runs {
        *queued_everywhere.entry(key.clone()).or_default() +=
            i64::try_from(requests.len()).unwrap_or(i64::MAX);
    }
    for owner in &owned {
        let github = jobs.get(&owner.job).copied();
        if let (Some(github), Some(key)) = (github, run_key(owner)) {
            let target = |label: &String| RunTarget {
                run_id: github.run_id,
                label: label.clone(),
                repository_id: github.repository_id,
                labels: github.labels.pool_labels.clone(),
            };
            if owner.pool_id != pool_id {
                // The run waits here too, until each of its jobs has a runner that
                // is up or placed: the first machine with room decides.
                let (_, everywhere) = coming.get(&key).copied().unwrap_or_default();
                let placed = everywhere - queued_everywhere.get(&key).copied().unwrap_or_default();
                if waiting.get(&key).is_none_or(|jobs| *jobs <= placed) {
                    continue;
                }
                // So a request it still has here keeps the run's turn.
                if let Some(runner) = queued_for_runs.get_mut(&key).and_then(Vec::pop) {
                    demand.queued_starts.push(QueuedStart {
                        runner,
                        after: demand.wanted.len(),
                        for_a_job: true,
                    });
                }
                let in_reach = offered
                    .get(&owner.job)
                    .is_some_and(|(_, eligible)| *eligible);
                if !in_reach && let Some(label) = &github.labels.run_label {
                    demand.out_of_reach.push(RunOutOfReach {
                        run: target(label),
                        after_wanted: demand.wanted.len(),
                        after_starts: demand.queued_starts.len(),
                    });
                }
            } else if let Some(covered) = covered.get_mut(&key)
                && *covered > 0
            {
                // The runners that are up or placed are for the run's first
                // jobs, those that still wait for a machine for the last.
                if let Some(queued) = queued_for_runs.get_mut(&key)
                    && i64::try_from(queued.len()).unwrap_or(i64::MAX) >= *covered
                    && let Some(runner) = queued.pop()
                {
                    demand.queued_starts.push(QueuedStart {
                        runner,
                        after: demand.wanted.len(),
                        for_a_job: true,
                    });
                }
                *covered -= 1;
            } else if let Some(label) = &github.labels.run_label {
                demand.wanted.push(RunnerPurpose::Run(target(label)));
            }
            continue;
        }
        if let Some(at) = one_each.iter().position(|runner| runner.takes(github)) {
            one_each.remove(at);
        } else if let Some(github) = github {
            demand.without_a_runner.push(JobWithoutRunner {
                at: demand.wanted.len(),
                repository_id: github.repository_id,
                labels: github.labels.pool_labels.clone(),
            });
        }
        for nth in 0..factor {
            if let Some(at) = spare.iter().position(|runner| runner.takes(github)) {
                let runner = spare.remove(at);
                if runner.queued {
                    demand.queued_starts.push(QueuedStart {
                        runner: runner.id,
                        after: demand.wanted.len(),
                        for_a_job: nth == 0,
                    });
                }
            } else {
                demand.wanted.push(RunnerPurpose::Plain);
            }
        }
    }
    let for_nothing = spare
        .iter()
        .filter(|runner| runner.queued)
        .map(|runner| runner.id.clone())
        .chain(queued_for_runs.into_values().flatten());
    let after = demand.wanted.len();
    demand
        .queued_starts
        .extend(for_nothing.map(|runner| QueuedStart {
            runner,
            after,
            for_a_job: false,
        }));
    if !idle.is_empty()
        && demand
            .wanted
            .iter()
            .any(|purpose| matches!(purpose, RunnerPurpose::Run(_)))
    {
        let mut connection = database.acquire().await?;
        let needed =
            crate::idle_runner::runners_jobs_need(&mut connection, pool_id, settled_before, shown)
                .await?;
        demand.spare_plain = idle;
        demand.spare_plain.retain(|runner| !needed.contains(runner));
        demand.kept_for_older_jobs = needed.by_older_jobs.into_iter().collect();
    }
    Ok(demand)
}

/// The start requests of a manual pool `pool_id` that a job waits behind (#405).
/// Nothing scales such a pool, so its jobs are not in its demand, but `GitHub`
/// gives them to its runners all the same. A job that a scaling pool counts too
/// is that pool's. One that several manual pools could run is the first's that
/// has a runner for it, there or on its way. Empty for any other pool.
async fn manual_starts(
    database: &SqlitePool,
    candidates: &[QueuedJobCandidate],
    pool_id: &str,
) -> Result<Vec<QueuedStart>, sqlx::Error> {
    let is_manual = |candidate: &&QueuedJobCandidate| {
        candidate.standing == PoolStanding::Manual && !candidate.per_run()
    };
    let mut starts = Vec::new();
    if !candidates
        .iter()
        .filter(is_manual)
        .any(|candidate| candidate.pool == pool_id)
    {
        return Ok(starts);
    }
    let mut taken = candidates
        .iter()
        .filter(|candidate| candidate.standing.scaler_counts())
        .map(|candidate| &candidate.job)
        .collect::<std::collections::HashSet<_>>();
    let mut spare = std::collections::HashMap::<&str, Vec<IdlePlainRunner>>::new();
    for candidate in candidates.iter().filter(is_manual) {
        if taken.contains(&candidate.job) {
            continue;
        }
        let pool = candidate.pool.as_str();
        if !spare.contains_key(pool) {
            spare.insert(pool, idle_plain_runners(database, pool).await?);
        }
        let runners = spare.entry(pool).or_default();
        let github = candidate.github.as_ref();
        if let Some(at) = runners.iter().position(|runner| runner.takes(github)) {
            taken.insert(&candidate.job);
            let runner = runners.remove(at);
            if runner.queued && pool == pool_id {
                starts.push(QueuedStart {
                    runner: runner.id,
                    after: 0,
                    for_a_job: true,
                });
            }
        }
    }
    Ok(starts)
}

/// A plain runner of a pool with no job yet, on its way or up.
#[derive(Clone, sqlx::FromRow)]
struct IdlePlainRunner {
    id: String,
    provider: String,
    os: String,
    architecture: String,
    target_repository_id: Option<i64>,
    /// Its start request still waits for a machine.
    queued: bool,
}

impl IdlePlainRunner {
    /// Whether it can take a plain job its pool owns: it is registered where
    /// the job is, and runs on a platform the job asks for. A job that names
    /// another architecture than the runner's own is for another platform, as in
    /// [`runner_takes_the_labels!`](crate::runner_takes_the_labels). `None` is a
    /// GitLab job, which a runner registered to no repository takes.
    fn takes(&self, job: Option<&GithubCandidate>) -> bool {
        let Some(job) = job else {
            return self.target_repository_id.is_none();
        };
        let labels = &job.labels.pool_labels;
        let another_architecture = labels.iter().any(|label| {
            ["x64", "arm64", "arm", "x86"]
                .iter()
                .any(|known| label.eq_ignore_ascii_case(known))
                && !label.eq_ignore_ascii_case(&self.architecture)
        });
        if another_architecture {
            return false;
        }
        self.target_repository_id
            .is_none_or(|repository| repository == job.repository_id)
            && labels.iter().all(|label| {
                label.eq_ignore_ascii_case(&self.os)
                    || label.eq_ignore_ascii_case(&self.architecture)
                    // The pool took the job on labels it offers.
                    || provider_supports_labels(
                        &self.provider,
                        std::slice::from_ref(label),
                        labels,
                        false,
                    )
            })
    }
}

/// The pool's plain runners with no job yet: those that still wait for a machine
/// last, since the first jobs go to runners that exist, then the newest first,
/// so that those a waiting job doesn't need have been idle longest. A runner on
/// the built-in host has that host's architecture, whatever its row says, as in
/// [`idle_runner`](crate::idle_runner). Binds the server's architecture and the pool.
const IDLE_PLAIN_RUNNERS: &str = "SELECT id,provider,os,target_repository_id,
            COALESCE((SELECT profile.architecture FROM workload_intents mine
                        JOIN pool_execution_profiles profile ON profile.id=mine.profile_id
                       WHERE mine.workload_id=runners.id),
                     CASE provider WHEN 'tart' THEN 'arm64' ELSE ? END) AS architecture,
            EXISTS (SELECT 1 FROM workload_intents request
              WHERE request.workload_id=runners.id AND request.status='queued') AS queued
       FROM runners
      WHERE pool_id=? AND status IN ('starting','online','idle') AND busy=0 AND deleted_at IS NULL
        AND target_run_id IS NULL
      ORDER BY queued,created_at DESC,id";

async fn idle_plain_runners(
    database: &SqlitePool,
    pool_id: &str,
) -> Result<Vec<IdlePlainRunner>, sqlx::Error> {
    sqlx::query_as(IDLE_PLAIN_RUNNERS)
        .bind(runner_arch_label())
        .bind(pool_id)
        .fetch_all(database)
        .await
}

/// The pool's runners for one run whose start request still waits for a machine,
/// by run and label (lower case), the oldest request last.
async fn queued_run_starts(
    database: &SqlitePool,
    pool_id: &str,
) -> Result<std::collections::HashMap<(i64, String), Vec<String>>, sqlx::Error> {
    let mut starts = std::collections::HashMap::<_, Vec<String>>::new();
    for (runner, run_id, label) in sqlx::query_as::<_, (String, i64, String)>(
        "SELECT runner.id,runner.target_run_id,lower(runner.target_run_label)
           FROM workload_intents request JOIN runners runner ON runner.id=request.workload_id
          WHERE request.status='queued' AND request.pool_id=? AND runner.target_run_id IS NOT NULL
            AND runner.status='starting' AND runner.deleted_at IS NULL
          ORDER BY request.created_at DESC,request.id DESC",
    )
    .bind(pool_id)
    .fetch_all(database)
    .await?
    {
        starts.entry((run_id, label)).or_default().push(runner);
    }
    Ok(starts)
}

/// Start requests by run, label and pool.
type RunRequests = std::collections::BTreeMap<(i64, String, String), Vec<String>>;

/// The start requests for runs that wait for a machine in pools other than
/// `pool_id`, by run, label (lower case) and pool, the newest first.
async fn run_requests_elsewhere(
    database: &SqlitePool,
    pool_id: &str,
) -> Result<RunRequests, sqlx::Error> {
    let mut waiting = RunRequests::new();
    for (request, run_id, label, pool) in sqlx::query_as::<_, (String, i64, String, String)>(
        "SELECT request.id,runner.target_run_id,lower(runner.target_run_label),request.pool_id
           FROM workload_intents request JOIN runners runner ON runner.id=request.workload_id
          WHERE request.status='queued' AND request.pool_id!=? AND runner.target_run_id IS NOT NULL
            AND runner.status='starting' AND runner.deleted_at IS NULL
          ORDER BY request.created_at DESC,request.id DESC",
    )
    .bind(pool_id)
    .fetch_all(database)
    .await?
    {
        waiting
            .entry((run_id, label, pool))
            .or_default()
            .push(request);
    }
    Ok(waiting)
}

/// Those of `waiting` that are for no job their pool counts, by run and label.
/// `coming` has each of those pools' runners on the way, and `served` the jobs it
/// counts; its runners that are up or placed are for the first of them.
fn spare_requests(
    waiting: RunRequests,
    coming: &std::collections::HashMap<(i64, String, String), i64>,
    served: &std::collections::HashMap<(i64, String, String), i64>,
) -> std::collections::HashMap<(i64, String), Vec<String>> {
    let mut spare = std::collections::HashMap::<_, Vec<String>>::new();
    for (key, mut requests) in waiting {
        let on_the_way = coming.get(&key).copied().unwrap_or_default();
        let jobs = served.get(&key).copied().unwrap_or_default();
        let surplus = usize::try_from(on_the_way - jobs).unwrap_or_default();
        requests.truncate(surplus);
        let (run_id, label, _) = key;
        spare.entry((run_id, label)).or_default().extend(requests);
    }
    spare
}

/// The pool's plain runners by provider, against the plain jobs it owns; a
/// runner registered for one run (#409) is in neither count.
pub async fn provider_capacities(
    database: &SqlitePool,
    pool_id: &str,
    providers: &[String],
    configured_labels: &[String],
) -> Result<Vec<ProviderCapacity>, sqlx::Error> {
    let mut capacities = providers
        .iter()
        .map(|provider| ProviderCapacity {
            provider: provider.clone(),
            queued: 0,
            active: 0,
            busy: 0,
        })
        .collect::<Vec<_>>();
    for job in queued_job_assignments(database, pool_id).await? {
        if let Some(provider) =
            compatible_runner_provider(providers, &job.labels, configured_labels, false)
            && let Some(capacity) = capacities
                .iter_mut()
                .find(|capacity| capacity.provider == provider)
        {
            capacity.queued = capacity.queued.saturating_add(1);
        }
    }
    let rows = sqlx::query(
        r#"SELECT provider,COUNT(*) AS active,
          COUNT(CASE WHEN busy=1 THEN 1 END) AS busy
          FROM runners WHERE pool_id=? AND deleted_at IS NULL AND target_run_id IS NULL
            AND status IN ('starting','online','idle','busy','paused','stopped')
          GROUP BY provider"#,
    )
    .bind(pool_id)
    .fetch_all(database)
    .await?;
    for row in rows {
        let provider = row.get::<String, _>("provider");
        if let Some(capacity) = capacities
            .iter_mut()
            .find(|capacity| capacity.provider == provider)
        {
            capacity.active = row.get("active");
            capacity.busy = row.get("busy");
        }
    }
    Ok(capacities)
}

/// The provider the pool's next plain runner should use.
pub async fn next_runner_provider(
    database: &SqlitePool,
    pool_id: &str,
    repository_id: Option<i64>,
    providers: &[String],
    configured_labels: &[String],
    factor: i64,
) -> Result<Option<String>, sqlx::Error> {
    let assignments = queued_job_assignments(database, pool_id).await?;
    let mut capacities = providers
        .iter()
        .map(|provider| ProviderCapacity {
            provider: provider.clone(),
            queued: 0,
            active: 0,
            busy: 0,
        })
        .collect::<Vec<_>>();
    for job in &assignments {
        if repository_id.is_none_or(|repository_id| repository_id == job.repository_id)
            && let Some(provider) =
                compatible_runner_provider(providers, &job.labels, configured_labels, false)
            && let Some(capacity) = capacities
                .iter_mut()
                .find(|capacity| capacity.provider == provider)
        {
            capacity.queued = capacity.queued.saturating_add(1);
        }
    }
    let rows = sqlx::query(
        r#"SELECT provider,COUNT(*) AS active,
          COUNT(CASE WHEN busy=1 THEN 1 END) AS busy
          FROM runners WHERE pool_id=? AND deleted_at IS NULL AND target_run_id IS NULL
            AND status IN ('starting','online','idle','busy','paused','stopped')
            AND (? IS NULL OR target_repository_id=?)
          GROUP BY provider"#,
    )
    .bind(pool_id)
    .bind(repository_id)
    .bind(repository_id)
    .fetch_all(database)
    .await?;
    for row in rows {
        let provider = row.get::<String, _>("provider");
        if let Some(capacity) = capacities
            .iter_mut()
            .find(|capacity| capacity.provider == provider)
        {
            capacity.active = row.get("active");
            capacity.busy = row.get("busy");
        }
    }
    if let Some(capacity) = capacities
        .iter()
        .enumerate()
        .filter(|(_, capacity)| provider_capacity_deficit(capacity, factor) > 0)
        .max_by(|(left_index, left), (right_index, right)| {
            provider_capacity_deficit(left, factor)
                .cmp(&provider_capacity_deficit(right, factor))
                .then_with(|| left.queued.cmp(&right.queued))
                .then_with(|| right_index.cmp(left_index))
        })
        .map(|(_, capacity)| capacity)
    {
        return Ok(Some(capacity.provider.clone()));
    }
    Ok(providers.first().cloned())
}

pub fn provider_capacity_deficit(capacity: &ProviderCapacity, factor: i64) -> i64 {
    capacity
        .busy
        .saturating_add(capacity.queued.saturating_mul(factor))
        .saturating_sub(capacity.active)
}

/// Labels of the queued jobs assigned to this pool that a plain runner serves,
/// with their repository. GitHub jobs only; fleet placement reads both
/// platforms' jobs, and those for one run's runners, through
/// [`fleet_queued_jobs`].
///
/// Here and wherever jobs count as queued, a job in a finished run doesn't:
/// GitHub sometimes leaves one listed as queued after its run completes, and
/// it never runs, so a runner for it would wait forever (and, once it's old
/// enough to be prioritised, take every new runner).
pub async fn queued_job_assignments(
    database: &SqlitePool,
    pool_id: &str,
) -> Result<Vec<QueuedJob>, sqlx::Error> {
    let owned = owned_queued_jobs(database, pool_id).await?;
    Ok(github_queued_jobs(database, pool_id, &owned)
        .await?
        .into_iter()
        .map(|(_, job)| job)
        .collect())
}

/// A queued job a pool owns, of either platform, as fleet placement counts
/// it ([`fleet_queued_jobs`]). A GitLab job carries nothing: it has no
/// repository, its tags were matched when the pool took it, and it is never
/// prioritised.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum FleetQueuedJob {
    Github(QueuedJob),
    Gitlab,
}

impl FleetQueuedJob {
    /// The GitHub job; `None` for a GitLab job.
    pub(crate) fn github(self) -> Option<QueuedJob> {
        match self {
            Self::Github(job) => Some(job),
            Self::Gitlab => None,
        }
    }
}

/// The queued jobs this pool owns, GitHub and GitLab alike, in owner order
/// (oldest first; see [`queued_job_owners`]): the demand fleet placement
/// attributes to the pool's platforms (#181). Ownership is read once, so it
/// agrees with [`assigned_queued_jobs`]. A GitHub job is listed as
/// [`queued_job_assignments`] lists it, and one whose job or run has changed
/// since ownership was read is left out as it is there. A GitLab job is a
/// pending job with no repository, and is never prioritised: prioritisation
/// is by GitHub repository.
pub(crate) async fn fleet_queued_jobs(
    database: &SqlitePool,
    pool_id: &str,
) -> Result<Vec<FleetQueuedJob>, sqlx::Error> {
    let owners = queued_job_owners(database)
        .await?
        .into_iter()
        .filter(|owner| owner.pool_id == pool_id)
        .collect::<Vec<_>>();
    let github_ids = owners
        .iter()
        .filter_map(|owner| match owner.job {
            QueuedJobKey::Github(job_id) => Some(job_id),
            QueuedJobKey::Gitlab { .. } => None,
        })
        .collect::<Vec<_>>();
    let mut github = github_queued_jobs(database, pool_id, &github_ids)
        .await?
        .into_iter()
        .collect::<std::collections::HashMap<_, _>>();
    Ok(owners
        .into_iter()
        .filter_map(|owner| match owner.job {
            QueuedJobKey::Github(job_id) => github.remove(&job_id).map(FleetQueuedJob::Github),
            QueuedJobKey::Gitlab { .. } => Some(FleetQueuedJob::Gitlab),
        })
        .collect())
}

/// The queued GitHub jobs among `owned`, by job id, oldest first; a job no
/// longer queued, or in a finished run, is left out.
async fn github_queued_jobs(
    database: &SqlitePool,
    pool_id: &str,
    owned: &[i64],
) -> Result<Vec<(i64, QueuedJob)>, sqlx::Error> {
    let sql = concat!(
        r#"SELECT wj.id AS job_id,wj.run_id,repo.id AS repository_id,wj.labels,wj.created_at,
          "#,
        prioritised_job!(),
        r#" AS prioritised FROM workflow_jobs wj
          JOIN workflow_runs wr ON wr.id=wj.run_id
          JOIN repositories repo ON repo.id=wr.repository_id
          WHERE wj.status='queued' AND wr.status!='completed'
            AND wj.id IN (SELECT value FROM json_each(?))
          ORDER BY wj.created_at,wj.id"#
    );
    let rows = sqlx::query(sql)
        .bind(pool_id)
        .bind(crate::now_millis())
        .bind(pool_id)
        .bind(serde_json::to_string(owned).unwrap_or_else(|_| "[]".into()))
        .fetch_all(database)
        .await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            let labels: Vec<String> =
                serde_json::from_str(row.get::<&str, _>("labels")).unwrap_or_default();
            let labels = crate::per_run::requested_labels(&labels, row.get("run_id"));
            (
                row.get("job_id"),
                QueuedJob {
                    repository_id: row.get("repository_id"),
                    labels: labels.pool_labels,
                    run_label: labels.run_label,
                    queued_at: row.get("created_at"),
                    prioritised: row.get("prioritised"),
                },
            )
        })
        .collect())
}

/// The pool's plain runners by repository, against the plain jobs it owns; a
/// runner registered for one run (#409) is in neither count.
pub async fn repository_capacities(
    database: &SqlitePool,
    pool_id: &str,
) -> Result<Vec<RepositoryCapacity>, sqlx::Error> {
    let sql = concat!(
        r#"SELECT repo.id,repo.installation_id,repo.owner,repo.name,
          COUNT(job.repository_id) AS queued,
          COALESCE(SUM(job.prioritised),0) AS prioritised,
          MIN(CASE WHEN job.prioritised THEN job.created_at END) AS prioritised_since,
          (SELECT COUNT(*) FROM runners runner
            WHERE runner.pool_id=? AND runner.target_repository_id=repo.id
              AND runner.deleted_at IS NULL AND runner.target_run_id IS NULL
              AND runner.status IN ('starting','online','idle','busy','paused','stopped')) AS active,
          (SELECT COUNT(*) FROM runners runner
            WHERE runner.pool_id=? AND runner.target_repository_id=repo.id
              AND runner.deleted_at IS NULL AND runner.busy=1 AND runner.target_run_id IS NULL
              AND runner.status IN ('starting','online','idle','busy','paused','stopped')) AS busy
          FROM runner_pool_repositories membership
          JOIN repositories repo ON repo.id=membership.repository_id
          LEFT JOIN (
            SELECT wr.repository_id,wj.created_at,"#,
        prioritised_job!(),
        r#" AS prioritised
            FROM workflow_jobs wj
            JOIN workflow_runs wr ON wr.id=wj.run_id
            WHERE wj.status='queued' AND wr.status!='completed'
              AND wj.id IN (SELECT value FROM json_each(?))
          ) job ON job.repository_id=repo.id
          WHERE membership.pool_id=? AND repo.archived=0
          GROUP BY repo.id
          ORDER BY membership.created_at,repo.id"#
    );
    let owned = owned_queued_jobs(database, pool_id).await?;
    let rows = sqlx::query(sql)
        .bind(pool_id)
        .bind(pool_id)
        .bind(pool_id)
        .bind(crate::now_millis())
        .bind(pool_id)
        .bind(serde_json::to_string(&owned).unwrap_or_else(|_| "[]".into()))
        .bind(pool_id)
        .fetch_all(database)
        .await?;
    Ok(rows
        .into_iter()
        .map(|row| RepositoryCapacity {
            repository_id: row.get("id"),
            installation_id: row.get("installation_id"),
            owner: row.get("owner"),
            name: row.get("name"),
            queued: row.get("queued"),
            active: row.get("active"),
            busy: row.get("busy"),
            prioritised: row.get("prioritised"),
            prioritised_since: row.get("prioritised_since"),
        })
        .collect())
}

pub fn repository_capacity_deficit(capacity: &RepositoryCapacity, factor: i64) -> i64 {
    capacity
        .busy
        .saturating_add(capacity.queued.saturating_mul(factor))
        .saturating_sub(capacity.active)
}

/// The repository the pool's next plain runner should be registered to.
pub async fn next_runner_repository(
    database: &SqlitePool,
    pool_id: &str,
    factor: i64,
) -> Result<Option<RepositoryCapacity>, sqlx::Error> {
    let mut capacities = repository_capacities(database, pool_id).await?;
    // Repositories with prioritised jobs still waiting for a runner go first,
    // the longest-waiting first.
    let urgency = |capacity: &RepositoryCapacity| {
        capacity
            .unmet_priority(factor)
            .map_or((1, 0), |since| (0, since))
    };
    capacities.sort_by(|left, right| {
        urgency(left)
            .cmp(&urgency(right))
            .then_with(|| {
                repository_capacity_deficit(right, factor)
                    .cmp(&repository_capacity_deficit(left, factor))
            })
            .then_with(|| right.queued.cmp(&left.queued))
            .then_with(|| left.active.cmp(&right.active))
            .then_with(|| left.repository_id.cmp(&right.repository_id))
    });
    Ok(capacities.into_iter().next())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connect_database_path;

    fn github(id: i64) -> QueuedJobKey {
        QueuedJobKey::Github(id)
    }

    /// A runner on the built-in host has that host's architecture, though its row,
    /// when it was started from the web app, only has the column's default (#405).
    #[tokio::test]
    async fn a_built_in_runner_has_its_hosts_architecture() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let database = connect_database_path(&directory.path().join("db.sqlite")).await?;
        sqlx::raw_sql(
            "INSERT INTO installations (id,account_id,account_login,account_type,target_type,repository_selection,created_at,updated_at)
               VALUES (1,1,'acme','Organization','Organization','all',1,1);
             INSERT INTO runner_pools (id,installation_id,name,scope,image,created_at,updated_at)
               VALUES ('pool',1,'pool','organization','runner:latest',1,1);
             INSERT INTO runners (id,pool_id,name,provider,os,status,created_at,updated_at)
               VALUES ('mac','pool','mac','tart','macos','online',1,1),
                      ('linux','pool','linux','docker','linux','online',2,2);",
        )
        .execute(&database)
        .await?;
        let runners = idle_plain_runners(&database, "pool").await?;
        let architectures: Vec<_> = runners
            .iter()
            .map(|runner| (runner.id.as_str(), runner.architecture.as_str()))
            .collect();
        assert_eq!(
            architectures,
            [("linux", runner_arch_label()), ("mac", "arm64")]
        );
        database.close().await;
        directory.close()?;
        Ok(())
    }

    /// A runner takes no job that asks for another architecture than its own,
    /// whichever one this server has (#405).
    #[test]
    fn a_runner_takes_no_job_for_another_architecture() {
        let job = |architecture: &str| GithubCandidate {
            run_id: 1,
            repository_id: 10,
            labels: crate::per_run::RequestedLabels {
                pool_labels: vec!["self-hosted".into(), "linux".into(), architecture.into()],
                run_label: None,
            },
            merge_queue: false,
            per_run_order: false,
            window_millis: 0,
            circuit_waits: false,
        };
        for own in ["x64", "arm64"] {
            let runner = IdlePlainRunner {
                id: "runner".into(),
                provider: "docker".into(),
                os: "linux".into(),
                architecture: own.into(),
                target_repository_id: None,
                queued: false,
            };
            for asked in ["x64", "arm64", "X64", "ARM64"] {
                assert_eq!(
                    runner.takes(Some(&job(asked))),
                    asked.eq_ignore_ascii_case(own),
                    "a runner for {own}, a job for {asked}"
                );
            }
        }
    }

    /// An offer of pool `pinned`, whose whole room is `whole`, to a job that only
    /// `platforms` run, with room for `room` jobs there (#400).
    fn on_platforms(
        id: i64,
        platforms: &[bool],
        room: PoolRoom,
        whole: PoolRoom,
        since: i64,
        per_run: bool,
    ) -> [Offer; 2] {
        let offer = |pool: &str, room, on_platforms| Offer {
            job: github(id),
            pool: pool.to_owned(),
            room,
            on_platforms,
            under_maximum: None,
            started: std::sync::Arc::default(),
            eligible: true,
            turn: Turn {
                since,
                ..Turn::default()
            },
            run: per_run.then(|| (1, "shared--run-1".to_owned())),
        };
        let plenty = PoolRoom {
            all: 100,
            for_runs: 100,
            plain: 100,
        };
        [
            offer("pinned", whole, Some((platforms.to_vec(), room))),
            offer("last", plenty, None),
        ]
    }

    fn passed_on(offers: Vec<[Offer; 2]>) -> Vec<QueuedJobKey> {
        assign_queued_jobs(offers.into_iter().flatten())
            .into_iter()
            .filter(|owner| owner.pool_id == "last")
            .map(|owner| owner.job)
            .collect()
    }

    /// A job that takes a place costs one job its place, not one for each limit.
    #[test]
    fn one_job_gives_up_its_place_for_a_job_with_an_earlier_turn() {
        let whole = PoolRoom {
            all: 5,
            for_runs: 2,
            plain: 5,
        };
        let linux = PoolRoom {
            all: 2,
            for_runs: 2,
            plain: 2,
        };
        let mac = PoolRoom {
            all: 3,
            for_runs: 2,
            plain: 3,
        };
        assert_eq!(
            passed_on(vec![
                on_platforms(1, &[false, true], mac, whole, 1, true),
                on_platforms(2, &[true, false], linux, whole, 2, true),
                on_platforms(3, &[true, false], linux, whole, 3, false),
                on_platforms(4, &[true, false], linux, whole, 0, true),
            ]),
            [github(2)]
        );
    }

    /// Jobs for one architecture and jobs for either share the machines they have in
    /// common, whichever kind is queued first.
    #[test]
    fn jobs_with_overlapping_platforms_share_their_room() {
        let room = |all| PoolRoom {
            all,
            for_runs: all,
            plain: all,
        };
        let either = |id| on_platforms(id, &[true, true, false], room(2), room(6), id, false);
        let arm = |id| on_platforms(id, &[false, true, false], room(2), room(6), id, false);
        assert_eq!(
            passed_on(vec![either(1), either(2), arm(3), arm(4)]),
            [github(3), github(4)]
        );
        assert_eq!(
            passed_on(vec![arm(1), arm(2), either(3), either(4)]),
            [github(3), github(4)]
        );
    }

    /// The place of a runner started for a run is none for a plain job, however old.
    #[test]
    fn a_plain_job_takes_no_place_of_a_runner_for_a_run() {
        let whole = PoolRoom {
            all: 2,
            for_runs: 2,
            plain: 1,
        };
        assert_eq!(
            passed_on(vec![
                on_platforms(1, &[true, false], whole, whole, 1, false),
                on_platforms(2, &[true, false], whole, whole, 2, false),
                on_platforms(3, &[true, false], whole, whole, 3, true),
            ]),
            [github(2)]
        );
    }

    /// A runner started for a run is that run's on the platform it runs: another run's
    /// job for the same platform goes on, and one for another platform stays.
    #[test]
    fn a_runner_for_a_run_counts_for_it_on_its_own_platform() {
        let room = |all, plain| PoolRoom {
            all,
            for_runs: all,
            plain,
        };
        let run = |id: i64| Some((id, format!("shared--run-{id}")));
        // One Linux runner started for run 7, and one free place on a Mac.
        let started: std::sync::Arc<[StartedFor]> = [StartedFor {
            run: (7, "shared--run-7".to_owned()),
            platforms: vec![true, false],
        }]
        .into();
        let offer = |id, linux: bool, of| {
            let there = if linux { room(1, 0) } else { room(1, 1) };
            on_platforms(id, &[linux, !linux], there, room(2, 1), id, true).map(|offer| Offer {
                run: run(of),
                started: std::sync::Arc::clone(&started),
                ..offer
            })
        };
        assert_eq!(
            passed_on(vec![
                offer(1, true, 8),
                offer(2, true, 7),
                offer(3, false, 8),
                offer(4, true, 7),
            ]),
            [github(1), github(4)]
        );
        // The Mac's place is run 7's as much as run 8's.
        assert_eq!(
            passed_on(vec![
                offer(1, false, 7),
                offer(2, true, 7),
                offer(3, false, 8),
            ]),
            [github(3)]
        );
    }

    /// Jobs no machine has room for wait in the pinned pool, the earliest turn first, up
    /// to its maximum. They cost no job with room its place.
    #[test]
    fn a_job_no_machine_has_room_for_waits_in_the_pinned_pool() {
        let room = |all, for_runs| PoolRoom {
            all,
            for_runs,
            plain: all,
        };
        let offer = |id, since| Offer {
            job: github(id),
            pool: "pinned".to_owned(),
            room: room(1, 1),
            on_platforms: None,
            under_maximum: Some(room(5, 2)),
            started: std::sync::Arc::default(),
            eligible: true,
            turn: Turn {
                since,
                ..Turn::default()
            },
            run: (id != 5).then(|| (1, "shared--run-1".to_owned())),
        };
        let waiting = assign_queued_jobs([
            offer(1, 1),
            offer(2, 4),
            offer(3, 2),
            offer(4, 3),
            offer(5, 9),
            Offer {
                eligible: false,
                ..offer(6, 0)
            },
        ]);
        assert_eq!(
            waiting
                .into_iter()
                .map(|owner| owner.over_capacity)
                .collect::<Vec<_>>(),
            [false, true, false, true, false, true]
        );
    }

    /// #400: queue ownership reads the few allocations still held, never the history.
    #[tokio::test]
    async fn the_held_allocations_are_read_from_their_own_index() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let database = connect_database_path(&directory.path().join("db.sqlite")).await?;
        let plan: Vec<String> = sqlx::query(sqlx::AssertSqlSafe(format!(
            "EXPLAIN QUERY PLAN {}",
            crate::fleet::targets::HELD_BY_DOMAIN
        )))
        .fetch_all(&database)
        .await?
        .iter()
        .map(|row| row.get("detail"))
        .collect();
        assert!(
            plan.iter()
                .any(|step| step.contains("capacity_allocations_held_idx")),
            "{plan:?}"
        );
        database.close().await;
        directory.close()?;
        Ok(())
    }

    /// #409: a pass reads a pool's idle plain runners, never every runner.
    #[tokio::test]
    async fn the_idle_plain_runners_are_searched_not_scanned() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let database = connect_database_path(&directory.path().join("db.sqlite")).await?;
        let plan: Vec<String> = sqlx::query(sqlx::AssertSqlSafe(format!(
            "EXPLAIN QUERY PLAN {IDLE_PLAIN_RUNNERS}"
        )))
        .fetch_all(&database)
        .await?
        .iter()
        .map(|row| row.get("detail"))
        .collect();
        assert!(
            plan.iter().any(|step| step.starts_with("SEARCH runners "))
                && !plan.iter().any(|step| step.starts_with("SCAN runners")),
            "{plan:?}"
        );
        database.close().await;
        directory.close()?;
        Ok(())
    }

    /// A job no pool has room for stays with its first pool, as
    /// `over_capacity`, and takes none of that pool's room: an ineligible
    /// pool with room to spare keeps it for the jobs it can run (#316).
    #[test]
    fn a_job_with_nowhere_to_go_uses_up_none_of_its_first_pools_room() {
        let owners = assign_queued_jobs([
            (github(1), "linux-host-i".to_owned(), 1, false),
            (github(1), "linux".to_owned(), 0, true),
            (github(2), "linux-host-i".to_owned(), 1, false),
            (github(2), "linux".to_owned(), 0, true),
            (github(3), "linux-host-i".to_owned(), 1, true),
        ]);
        let got: Vec<_> = owners
            .iter()
            .map(|owner| (owner.pool_id.as_str(), owner.over_capacity))
            .collect();
        assert_eq!(
            got,
            [
                ("linux-host-i", true),
                ("linux-host-i", true),
                ("linux-host-i", false)
            ]
        );
    }

    #[test]
    fn effective_labels_include_supported_runner_system_labels() {
        let labels = effective_runner_labels(
            "docker",
            &["gridops".into(), "SELF-HOSTED".into(), "pool-a".into()],
            false,
        );
        assert!(labels.iter().any(|label| label == "self-hosted"));
        assert!(labels.iter().any(|label| label == "linux"));
        assert!(labels.iter().any(|label| label == runner_arch_label()));
        assert!(labels.iter().any(|label| label == "gridops"));
        assert!(labels.iter().any(|label| label == "pool-a"));
        assert_eq!(
            labels
                .iter()
                .filter(|label| label.eq_ignore_ascii_case("self-hosted"))
                .count(),
            1
        );
    }

    #[test]
    fn unsupported_system_labels_are_not_treated_as_available() {
        assert!(runner_supports_system_label("docker", "self-hosted"));
        assert!(runner_supports_system_label("docker", "Linux"));
        assert!(runner_supports_system_label("docker", runner_arch_label()));
        assert!(!runner_supports_system_label("docker", "windows"));
        assert!(runner_supports_system_label("tart", "macOS"));
        assert!(runner_supports_system_label("tart", "arm64"));
        assert!(!runner_supports_system_label("tart", "linux"));
        assert!(
            !effective_runner_labels("docker", &["macOS".into()], false)
                .iter()
                .any(|label| label.eq_ignore_ascii_case("macos"))
        );
    }

    #[test]
    fn every_linux_runner_takes_the_shared_linux_label() {
        // Docker runners carry it whether or not the pool lists it, once.
        for configured in [vec![], vec!["Self-Hosted-Linux".to_owned()]] {
            let labels = effective_runner_labels("docker", &configured, false);
            assert_eq!(
                labels
                    .iter()
                    .filter(|label| label.eq_ignore_ascii_case(LINUX_RUNNER_LABEL))
                    .count(),
                1,
                "{labels:?}"
            );
        }
        assert!(provider_supports_labels(
            "docker",
            &["self-hosted-linux".into()],
            &[],
            false
        ));
        // A macOS VM isn't a Linux runner, even if its pool lists the label.
        assert!(!provider_supports_labels(
            "tart",
            &["self-hosted-linux".into()],
            &["self-hosted-linux".into()],
            false
        ));
        assert!(
            !effective_runner_labels("tart", &[], false)
                .iter()
                .any(|label| label.eq_ignore_ascii_case(LINUX_RUNNER_LABEL))
        );
        // And macOS runners carry theirs, which Linux ones don't.
        assert!(provider_supports_labels(
            "tart",
            &["self-hosted-macos".into()],
            &[],
            false
        ));
        assert!(!provider_supports_labels(
            "docker",
            &["self-hosted-macos".into()],
            &["self-hosted-macos".into()],
            false
        ));
        assert!(
            effective_runner_labels("tart", &[], false)
                .iter()
                .any(|label| label.eq_ignore_ascii_case(MACOS_RUNNER_LABEL))
        );
        assert!(
            !effective_runner_labels("docker", &[], false)
                .iter()
                .any(|label| label.eq_ignore_ascii_case(MACOS_RUNNER_LABEL))
        );
    }

    #[test]
    fn mixed_pools_choose_the_provider_that_matches_job_system_labels() {
        let providers = vec!["docker".into(), "tart".into()];
        let configured = vec!["gridops".into(), "release".into()];
        assert_eq!(
            compatible_runner_provider(
                &providers,
                &["self-hosted".into(), "macOS".into(), "release".into()],
                &configured,
                false,
            ),
            Some("tart".into())
        );
        assert_eq!(
            compatible_runner_provider(
                &providers,
                &["self-hosted".into(), "linux".into()],
                &configured,
                false,
            ),
            Some("docker".into())
        );
        assert_eq!(
            compatible_runner_provider(
                &providers,
                &["self-hosted".into(), "windows".into()],
                &configured,
                false,
            ),
            None
        );
        assert_eq!(
            compatible_runner_provider(&providers, &["self-hosted".into()], &configured, false),
            Some("docker".into())
        );
    }

    #[test]
    fn an_exclusive_pool_skips_the_catch_all_labels() {
        for provider in ["docker", "tart"] {
            let labels = effective_runner_labels(
                provider,
                &["gridops".into(), "Self-Hosted-Linux".into()],
                true,
            );
            assert!(labels.iter().any(|label| label == "gridops"), "{labels:?}");
            assert!(
                !labels.iter().any(|label| is_catch_all_label(label)),
                "{labels:?}"
            );
        }
        // Its own labels still match; the catch-all does not, even listed.
        let own = ["self-hosted".to_owned(), "gridops".to_owned()];
        assert!(provider_supports_labels(
            "docker",
            &own,
            &["gridops".into()],
            true
        ));
        for catch_all in ["self-hosted-linux", "self-hosted-macos"] {
            assert!(!provider_supports_labels(
                if catch_all.ends_with("linux") {
                    "docker"
                } else {
                    "tart"
                },
                &[catch_all.into()],
                &[catch_all.into()],
                true
            ));
        }
    }

    #[test]
    fn scale_target_is_idempotent_for_the_same_queued_work() {
        assert_eq!(scale_up_target(0, 0, 1, 1, 10), 1);
        assert_eq!(scale_up_target(1, 0, 1, 1, 10), 1);
        assert_eq!(scale_up_target(1, 1, 1, 1, 10), 2);
        assert_eq!(scale_up_target(2, 1, 1, 1, 10), 2);
    }

    #[tokio::test]
    async fn provisioning_chooses_the_provider_with_an_unfilled_queue() -> anyhow::Result<()> {
        let directory_temp = tempfile::Builder::new()
            .prefix("gridops-provider-placement-test-")
            .tempdir()?;
        let directory = directory_temp.path().to_path_buf();
        let database = connect_database_path(&directory.join("gridops.sqlite")).await?;
        sqlx::raw_sql(
            r#"
            INSERT INTO installations (id,account_id,account_login,account_type,target_type,repository_selection,created_at,updated_at)
              VALUES (1,1,'octo-org','Organization','Organization','all',1,1);
            INSERT INTO repositories (id,installation_id,owner,name,full_name,private,default_branch,html_url,last_synced_at,created_at,updated_at)
              VALUES (10,1,'octo-org','gridops','octo-org/gridops',0,'master','https://github.com/octo-org/gridops',1,1,1);
            INSERT INTO runner_pools (id,installation_id,repository_id,name,scope,provider,providers,labels,image,docker_image,tart_image,autoscaling_enabled,created_at,updated_at)
              VALUES ('mixed',1,10,'mixed','repository','docker','["docker","tart"]','["mixed"]','runner:latest','runner:latest','macos-base',1,1,1);
            INSERT INTO runner_pool_repositories (pool_id,repository_id,created_at)
              VALUES ('mixed',10,1);
            INSERT INTO workflow_runs (id,repository_id,workflow_name,run_number,event,status,head_sha,html_url,github_created_at,github_updated_at,created_at,updated_at)
              VALUES (20,10,'CI',1,'push','queued','abc123','https://github.com/octo-org/gridops/actions/runs/20',1,1,1,1);
            INSERT INTO workflow_jobs (id,run_id,name,status,labels,html_url,created_at,updated_at)
              VALUES
              (30,20,'linux','queued','["self-hosted","linux"]','https://github.com/octo-org/gridops/actions/runs/20/job/30',1,1),
              (31,20,'macos','queued','["self-hosted","macOS"]','https://github.com/octo-org/gridops/actions/runs/20/job/31',2,2);
            INSERT INTO runners (id,pool_id,target_repository_id,name,provider,status,created_at,updated_at)
              VALUES ('linux-runner','mixed',10,'mixed-linux','docker','online',1,1);
            "#,
        )
        .execute(&database)
        .await?;

        let providers = vec!["docker".into(), "tart".into()];
        assert_eq!(
            next_runner_provider(
                &database,
                "mixed",
                Some(10),
                &providers,
                &["mixed".into()],
                1,
            )
            .await?,
            Some("tart".into())
        );

        database.close().await;
        directory_temp.close()?;
        Ok(())
    }

    #[tokio::test]
    async fn a_platform_job_is_owned_by_any_pool_of_that_platform_not_just_ones_that_list_the_label()
    -> anyhow::Result<()> {
        let directory_temp = tempfile::Builder::new()
            .prefix("gridops-linux-label-test-")
            .tempdir()?;
        let directory = directory_temp.path().to_path_buf();
        let database = connect_database_path(&directory.join("gridops.sqlite")).await?;
        // 'plain' never lists self-hosted-linux and 'mac' is Tart only.
        sqlx::raw_sql(
            r#"
            INSERT INTO installations (id,account_id,account_login,account_type,target_type,repository_selection,created_at,updated_at)
              VALUES (1,1,'octo-org','Organization','Organization','all',1,1);
            INSERT INTO repositories (id,installation_id,owner,name,full_name,private,default_branch,html_url,last_synced_at,created_at,updated_at)
              VALUES (10,1,'octo-org','gridops','octo-org/gridops',0,'master','https://github.com/octo-org/gridops',1,1,1);
            INSERT INTO runner_pools (id,installation_id,repository_id,name,scope,provider,providers,labels,image,docker_image,tart_image,autoscaling_enabled,created_at,updated_at)
              VALUES
              ('plain',1,10,'plain','repository','docker','["docker"]','["gridops"]','runner:latest','runner:latest','macos-base',1,1,1),
              ('mac',1,10,'mac','repository','tart','["tart"]','["self-hosted-linux"]','runner:latest','runner:latest','macos-base',1,2,2);
            INSERT INTO runner_pool_repositories (pool_id,repository_id,created_at)
              VALUES ('plain',10,1),('mac',10,1);
            INSERT INTO workflow_runs (id,repository_id,workflow_name,run_number,event,status,head_sha,html_url,github_created_at,github_updated_at,created_at,updated_at)
              VALUES (20,10,'CI',1,'push','queued','abc123','https://github.com/octo-org/gridops/actions/runs/20',1,1,1,1);
            INSERT INTO workflow_jobs (id,run_id,name,status,labels,html_url,created_at,updated_at)
              VALUES
              (30,20,'test','queued','["self-hosted-linux"]','https://github.com/octo-org/gridops/actions/runs/20/job/30',1,1),
              (31,20,'build','queued','["self-hosted-macos"]','https://github.com/octo-org/gridops/actions/runs/20/job/31',2,2);
            "#,
        )
        .execute(&database)
        .await?;

        assert_eq!(assigned_queued_jobs(&database, "plain").await?, 1);
        assert_eq!(assigned_queued_jobs(&database, "mac").await?, 1);

        database.close().await;
        directory_temp.close()?;
        Ok(())
    }

    #[tokio::test]
    async fn each_pool_offers_the_platform_labels_of_the_platforms_it_runs_on() -> anyhow::Result<()>
    {
        let (directory, database) = ownership_fixture(
            r#"
            INSERT INTO runner_pools (id,installation_id,repository_id,name,scope,provider,providers,labels,image,docker_image,tart_image,autoscaling_enabled,created_at,updated_at)
              VALUES
              ('docker',1,NULL,'docker','organization','docker','["docker"]','["macos"]','runner:latest','runner:latest','base',1,1,1),
              ('tart',1,NULL,'tart','organization','tart','["tart"]','[]','runner:latest','runner:latest','base',1,2,2),
              ('machines',1,NULL,'machines','organization','docker','["docker"]','[]','runner:latest','runner:latest','base',1,3,3);
            INSERT INTO pool_execution_profiles (id,pool_id,name,enabled,runtime_kind,execution_os,architecture,mode,image,cpu_millis,memory_mib,disk_bytes,placement,archived_at,created_at,updated_at)
              VALUES
              ('windows','machines','windows',1,'native_process','windows','x64','ephemeral','native',1000,1024,0,'machines',NULL,1,1),
              ('off','machines','off',0,'docker','linux','arm64','ephemeral','runner',1000,1024,0,'machines',NULL,1,1),
              ('gone','machines','gone',1,'tart_vm','macos','arm64','ephemeral','base',1000,1024,0,'machines',5,1,1);
            "#,
        )
        .await?;

        let labels = pool_platform_labels(&database).await?;
        let host = runner_arch_label().to_lowercase();
        let mut docker = vec![
            "linux".to_owned(),
            host.clone(),
            LINUX_RUNNER_LABEL.to_owned(),
        ];
        docker.sort();
        // A configured `macos` label offers no macOS platform.
        assert_eq!(labels.get("docker"), Some(&docker));
        assert_eq!(
            labels.get("tart"),
            Some(&vec![
                "arm64".to_owned(),
                "macos".to_owned(),
                MACOS_RUNNER_LABEL.to_owned()
            ])
        );
        // Runs on machines only, so the built-in host's Linux is not offered;
        // disabled and archived platforms are not offered either.
        assert_eq!(
            labels.get("machines"),
            Some(&vec!["windows".to_owned(), "x64".to_owned()])
        );

        database.close().await;
        directory.close()?;
        Ok(())
    }

    #[tokio::test]
    async fn jobs_left_queued_in_a_finished_run_dont_count() -> anyhow::Result<()> {
        let directory_temp = tempfile::Builder::new()
            .prefix("gridops-finished-run-queue-test-")
            .tempdir()?;
        let directory = directory_temp.path().to_path_buf();
        let database = connect_database_path(&directory.join("gridops.sqlite")).await?;
        // Run 21 finished but GitHub still lists its old job 32 as queued.
        sqlx::raw_sql(
            r#"
            INSERT INTO installations (id,account_id,account_login,account_type,target_type,repository_selection,created_at,updated_at)
              VALUES (1,1,'octo-org','Organization','Organization','all',1,1);
            INSERT INTO repositories (id,installation_id,owner,name,full_name,private,default_branch,html_url,last_synced_at,created_at,updated_at)
              VALUES (10,1,'octo-org','gridops','octo-org/gridops',0,'master','https://github.com/octo-org/gridops',1,1,1);
            INSERT INTO runner_pools (id,installation_id,repository_id,name,scope,provider,providers,labels,image,docker_image,autoscaling_enabled,created_at,updated_at)
              VALUES ('linux',1,10,'linux','repository','docker','["docker"]','["linux"]','runner:latest','runner:latest',1,1,1);
            INSERT INTO runner_pool_repositories (pool_id,repository_id,created_at)
              VALUES ('linux',10,1);
            INSERT INTO workflow_runs (id,repository_id,workflow_name,run_number,event,status,head_sha,html_url,github_created_at,github_updated_at,created_at,updated_at)
              VALUES
              (20,10,'CI',2,'push','queued','abc123','https://github.com/octo-org/gridops/actions/runs/20',1,1,1,1),
              (21,10,'Release',1,'push','completed','abc122','https://github.com/octo-org/gridops/actions/runs/21',1,1,1,1);
            INSERT INTO workflow_jobs (id,run_id,name,status,labels,html_url,created_at,updated_at)
              VALUES
              (30,20,'test','queued','["self-hosted","linux"]','https://github.com/octo-org/gridops/actions/runs/20/job/30',9999999999999,9999999999999),
              (32,21,'publish','queued','["self-hosted","linux"]','https://github.com/octo-org/gridops/actions/runs/21/job/32',1,1);
            "#,
        )
        .execute(&database)
        .await?;

        let jobs = queued_job_assignments(&database, "linux").await?;
        assert_eq!(jobs.len(), 1);
        assert!(!jobs[0].prioritised);
        assert_eq!(assigned_queued_jobs(&database, "linux").await?, 1);
        let capacities = repository_capacities(&database, "linux").await?;
        assert_eq!(capacities.len(), 1);
        assert_eq!((capacities[0].queued, capacities[0].prioritised), (1, 0));

        database.close().await;
        directory_temp.close()?;
        Ok(())
    }

    /// A database with one organization, repositories 10 and 11, and `extra`
    /// (pools, runners and jobs) applied on top.
    async fn ownership_fixture(extra: &str) -> anyhow::Result<(tempfile::TempDir, SqlitePool)> {
        let directory = tempfile::Builder::new()
            .prefix("gridops-capacity-ownership-test-")
            .tempdir()?;
        let database = connect_database_path(&directory.path().join("gridops.sqlite")).await?;
        sqlx::raw_sql(
            r#"
            INSERT INTO installations (id,account_id,account_login,account_type,target_type,repository_selection,created_at,updated_at)
              VALUES (1,1,'octo-org','Organization','Organization','all',1,1);
            INSERT INTO repositories (id,installation_id,owner,name,full_name,private,default_branch,html_url,last_synced_at,created_at,updated_at)
              VALUES
              (10,1,'octo-org','gridops','octo-org/gridops',0,'master','https://github.com/octo-org/gridops',1,1,1),
              (11,1,'octo-org','other','octo-org/other',0,'master','https://github.com/octo-org/other',1,1,1);
            INSERT INTO workflow_runs (id,repository_id,workflow_name,run_number,event,status,head_sha,html_url,github_created_at,github_updated_at,created_at,updated_at)
              VALUES (20,10,'CI',1,'push','queued','abc123','https://github.com/octo-org/gridops/actions/runs/20',1,1,1,1);
            "#,
        )
        .execute(&database)
        .await?;
        sqlx::raw_sql(sqlx::AssertSqlSafe(extra.to_owned()))
            .execute(&database)
            .await?;
        Ok((directory, database))
    }

    /// An organization pool carrying the `shared` label.
    fn org_pool(id: &str, created_at: i64, max_count: i64) -> String {
        format!(
            "INSERT INTO runner_pools (id,installation_id,repository_id,name,scope,labels,image,max_count,autoscaling_enabled,created_at,updated_at)
              VALUES ('{id}',1,NULL,'{id}','organization','[\"shared\"]','runner:latest',{max_count},1,{created_at},{created_at});"
        )
    }

    /// A repository pool on repository 10 carrying the `shared` label.
    fn repository_pool(id: &str, created_at: i64, max_count: i64) -> String {
        format!(
            "INSERT INTO runner_pools (id,installation_id,repository_id,name,scope,labels,image,max_count,autoscaling_enabled,created_at,updated_at)
              VALUES ('{id}',1,10,'{id}','repository','[\"shared\"]','runner:latest',{max_count},1,{created_at},{created_at});
            INSERT INTO runner_pool_repositories (pool_id,repository_id,created_at) VALUES ('{id}',10,1);"
        )
    }

    /// `count` runners in the pool with the given status and busy flag.
    fn pool_runners(pool: &str, tag: &str, count: usize, status: &str, busy: bool) -> String {
        (0..count)
            .map(|index| {
                format!(
                    "INSERT INTO runners (id,pool_id,target_repository_id,name,status,busy,created_at,updated_at)
                      VALUES ('{pool}-{tag}-{index}','{pool}',10,'{pool}-{tag}-{index}','{status}',{},1,1);",
                    i64::from(busy)
                )
            })
            .collect::<Vec<_>>()
            .concat()
    }

    /// Queued `shared` jobs on repository 10 with the given ids; each is queued
    /// at its id, so lower ids are older.
    fn shared_jobs(ids: std::ops::Range<i64>) -> String {
        ids.map(|id| {
                format!(
                    "INSERT INTO workflow_jobs (id,run_id,name,status,labels,html_url,created_at,updated_at)
                      VALUES ({id},20,'job-{id}','queued','[\"self-hosted\",\"shared\"]','https://github.com/octo-org/gridops/actions/runs/20/job/{id}',{id},{id});"
                )
            })
            .collect::<Vec<_>>()
            .concat()
    }

    /// The queue times of the jobs the pool owns, checking that the count and
    /// the per-job list agree.
    async fn owned(database: &SqlitePool, pool_id: &str) -> anyhow::Result<Vec<i64>> {
        let jobs = queued_job_assignments(database, pool_id).await?;
        let count = assigned_queued_jobs(database, pool_id).await?;
        assert_eq!(
            i64::try_from(jobs.len())?,
            count,
            "{pool_id}: assignment list and count disagree"
        );
        Ok(jobs.into_iter().map(|job| job.queued_at).collect())
    }

    #[tokio::test]
    async fn a_saturated_pool_passes_queued_jobs_to_the_next_compatible_pool() -> anyhow::Result<()>
    {
        let (directory, database) = ownership_fixture(&format!(
            "{}{}{}{}",
            org_pool("older", 1, 2),
            org_pool("newer", 2, 10),
            pool_runners("older", "busy", 2, "busy", true),
            shared_jobs(100..103),
        ))
        .await?;

        assert_eq!(owned(&database, "older").await?, Vec::<i64>::new());
        assert_eq!(owned(&database, "newer").await?, vec![100, 101, 102]);
        // The same state gives the same owners.
        assert_eq!(owned(&database, "newer").await?, vec![100, 101, 102]);

        database.close().await;
        directory.close()?;
        Ok(())
    }

    #[tokio::test]
    async fn an_exclusive_pool_never_owns_a_catch_all_job_but_owns_its_own_labels()
    -> anyhow::Result<()> {
        // 'main' is saturated, so a catch-all job would normally pass to
        // 'light'; 'light' is exclusive, so it stays with 'main' and 'light'
        // offers no catch-all label. A job that asks for 'light' still goes there.
        let (directory, database) = ownership_fixture(&format!(
            "{}{}{}{}{}",
            org_pool("main", 1, 1),
            org_pool("light", 2, 10),
            "INSERT INTO runner_pool_exclusive_labels (pool_id) VALUES ('light');",
            pool_runners("main", "busy", 1, "busy", true),
            "INSERT INTO workflow_jobs (id,run_id,name,status,labels,html_url,created_at,updated_at)
              VALUES
              (100,20,'a','queued','[\"self-hosted\",\"self-hosted-linux\"]','https://github.com/octo-org/gridops/actions/runs/20/job/100',1,1),
              (101,20,'b','queued','[\"self-hosted\",\"self-hosted-linux\",\"shared\"]','https://github.com/octo-org/gridops/actions/runs/20/job/101',2,2);"
        ))
        .await?;

        assert_eq!(owned(&database, "light").await?, Vec::<i64>::new());
        assert_eq!(owned(&database, "main").await?, vec![1, 2]);
        let labels = pool_platform_labels(&database).await?;
        assert!(
            !labels["light"]
                .iter()
                .any(|label| is_catch_all_label(label)),
            "{labels:?}"
        );
        assert!(
            labels["main"]
                .iter()
                .any(|label| label == LINUX_RUNNER_LABEL)
        );

        // A job asking for the pool's own name still goes to it.
        sqlx::query(
            "INSERT INTO workflow_jobs (id,run_id,name,status,labels,html_url,created_at,updated_at)
              VALUES (102,20,'c','queued','[\"self-hosted\",\"light\"]','https://github.com/octo-org/gridops/actions/runs/20/job/102',3,3)",
        )
        .execute(&database)
        .await?;
        sqlx::query("UPDATE runner_pools SET labels='[\"light\"]' WHERE id='light'")
            .execute(&database)
            .await?;
        assert_eq!(owned(&database, "light").await?, vec![3]);

        database.close().await;
        directory.close()?;
        Ok(())
    }

    #[tokio::test]
    async fn ownership_names_each_jobs_pool_and_whether_it_outgrew_every_pool() -> anyhow::Result<()>
    {
        // 'older' is full, so 100-101 go to 'newer' (room 2 of max 2); 102 finds
        // both full and stays with the first candidate; 'gone' needs a label no
        // pool has and has no owner at all.
        let (directory, database) = ownership_fixture(&format!(
            "{}{}{}{}{}",
            org_pool("older", 1, 1),
            org_pool("newer", 2, 2),
            pool_runners("older", "busy", 1, "busy", true),
            shared_jobs(100..103),
            "INSERT INTO workflow_jobs (id,run_id,name,status,labels,html_url,created_at,updated_at)
              VALUES (200,20,'gone','queued','[\"self-hosted\",\"no-such-label\"]','https://github.com/octo-org/gridops/actions/runs/20/job/200',1,1);",
        ))
        .await?;

        let owners = queued_job_ownership(&database).await?;
        let summary = owners
            .iter()
            .map(|owner| (owner.job_id, owner.pool_id.as_str(), owner.over_capacity))
            .collect::<Vec<_>>();
        assert_eq!(
            summary,
            vec![
                (100, "newer", false),
                (101, "newer", false),
                (102, "older", true)
            ]
        );
        // The per-pool counts come from the same ownership.
        assert_eq!(owned(&database, "newer").await?, vec![100, 101]);
        assert_eq!(owned(&database, "older").await?, vec![102]);

        database.close().await;
        directory.close()?;
        Ok(())
    }

    #[tokio::test]
    async fn a_pool_keeps_the_jobs_it_scaled_for_until_the_full_pool_frees_a_runner()
    -> anyhow::Result<()> {
        // Issue #42, across reconcile ticks. The scale-down path
        // (maybe_scale_down) keeps a pool's runners only while
        // assigned_queued_jobs is above zero, so the pool that takes a full
        // pool's jobs must keep counting them while its new runners start,
        // or it would scale straight back down and the jobs would wait.
        let (directory, database) = ownership_fixture(&format!(
            "{}{}{}{}",
            org_pool("older", 1, 2),
            org_pool("newer", 2, 10),
            pool_runners("older", "busy", 2, "busy", true),
            shared_jobs(100..103),
        ))
        .await?;

        // Tick 1: 'older' is full, so 'newer' owns every job and scales up.
        assert_eq!(owned(&database, "older").await?, Vec::<i64>::new());
        assert_eq!(owned(&database, "newer").await?, vec![100, 101, 102]);

        // Tick 2: 'newer' has started three runners that are not on a job
        // yet. Idle and starting runners are room, not load, so it still owns
        // the jobs and is not scaled down; 'older' does not take them back.
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "{}{}",
            pool_runners("newer", "starting", 1, "starting", false),
            pool_runners("newer", "idle", 2, "online", false),
        )))
        .execute(&database)
        .await?;
        for _ in 0..2 {
            assert_eq!(owned(&database, "older").await?, Vec::<i64>::new());
            assert_eq!(owned(&database, "newer").await?, vec![100, 101, 102]);
        }

        // Tick 3: one of 'older's runners finishes and goes idle, so 'older'
        // has room for one job again and takes back the oldest; the other two
        // stay with 'newer'. Nothing is counted twice or dropped.
        sqlx::raw_sql("UPDATE runners SET status='online',busy=0 WHERE id='older-busy-0';")
            .execute(&database)
            .await?;
        assert_eq!(owned(&database, "older").await?, vec![100]);
        assert_eq!(owned(&database, "newer").await?, vec![101, 102]);

        database.close().await;
        directory.close()?;
        Ok(())
    }

    #[tokio::test]
    async fn a_pool_with_room_keeps_its_queued_jobs() -> anyhow::Result<()> {
        let (directory, database) = ownership_fixture(&format!(
            "{}{}{}{}",
            org_pool("older", 1, 10),
            org_pool("newer", 2, 10),
            pool_runners("older", "busy", 2, "busy", true),
            shared_jobs(100..103),
        ))
        .await?;

        assert_eq!(owned(&database, "older").await?, vec![100, 101, 102]);
        assert_eq!(owned(&database, "newer").await?, Vec::<i64>::new());

        database.close().await;
        directory.close()?;
        Ok(())
    }

    #[tokio::test]
    async fn a_partly_busy_pool_keeps_only_the_oldest_jobs_it_has_room_for() -> anyhow::Result<()> {
        // Room is max 4 less 2 busy: the idle runner can take a job and the
        // pool can start one more.
        let (directory, database) = ownership_fixture(&format!(
            "{}{}{}{}{}",
            org_pool("older", 1, 4),
            org_pool("newer", 2, 10),
            pool_runners("older", "busy", 2, "busy", true),
            pool_runners("older", "idle", 1, "idle", false),
            shared_jobs(100..105),
        ))
        .await?;

        assert_eq!(owned(&database, "older").await?, vec![100, 101]);
        assert_eq!(owned(&database, "newer").await?, vec![102, 103, 104]);

        // A newer job never takes room from an older one, so the older jobs
        // keep their owners as the queue grows.
        sqlx::raw_sql(sqlx::AssertSqlSafe(shared_jobs(105..106)))
            .execute(&database)
            .await?;
        assert_eq!(owned(&database, "older").await?, vec![100, 101]);
        assert_eq!(owned(&database, "newer").await?, vec![102, 103, 104, 105]);

        database.close().await;
        directory.close()?;
        Ok(())
    }

    #[tokio::test]
    async fn when_every_compatible_pool_is_full_the_first_pool_keeps_the_jobs() -> anyhow::Result<()>
    {
        let (directory, database) = ownership_fixture(&format!(
            "{}{}{}{}{}",
            org_pool("older", 1, 2),
            org_pool("newer", 2, 1),
            pool_runners("older", "busy", 2, "busy", true),
            pool_runners("newer", "busy", 1, "busy", true),
            shared_jobs(100..103),
        ))
        .await?;

        assert_eq!(owned(&database, "older").await?, vec![100, 101, 102]);
        assert_eq!(owned(&database, "newer").await?, Vec::<i64>::new());

        database.close().await;
        directory.close()?;
        Ok(())
    }

    #[tokio::test]
    async fn repository_pools_go_first_and_pass_overflow_to_organization_pools()
    -> anyhow::Result<()> {
        // The organization pool is older, but the repository pool still
        // outranks it while it has room.
        let (directory, database) = ownership_fixture(&format!(
            "{}{}{}{}",
            org_pool("org", 0, 10),
            repository_pool("repo", 5, 3),
            pool_runners("repo", "busy", 1, "busy", true),
            shared_jobs(100..104),
        ))
        .await?;

        assert_eq!(owned(&database, "repo").await?, vec![100, 101]);
        assert_eq!(owned(&database, "org").await?, vec![102, 103]);

        database.close().await;
        directory.close()?;
        Ok(())
    }

    /// Marks a pool "Choose first" (#310).
    fn choose_first(pool: &str) -> String {
        format!("UPDATE runner_pools SET choose_first=1 WHERE id='{pool}';")
    }

    /// Marks a pool "Choose last" (#310).
    fn choose_last(pool: &str) -> String {
        format!("UPDATE runner_pools SET choose_last=1 WHERE id='{pool}';")
    }

    #[tokio::test]
    async fn choose_first_pools_own_jobs_first_and_choose_last_pools_only_the_overflow()
    -> anyhow::Result<()> {
        // #310: three overlapping organization pools, created in the reverse
        // of the order they should be chosen in. 'first' and 'plain' have room
        // for two jobs each; 'last' has room for the rest.
        let (directory, database) = ownership_fixture(&format!(
            "{}{}{}{}{}{}",
            org_pool("last", 1, 10),
            org_pool("plain", 2, 2),
            org_pool("first", 3, 2),
            choose_last("last"),
            choose_first("first"),
            shared_jobs(100..105),
        ))
        .await?;

        // The first-marked pool created last wins; the unmarked pool takes
        // what it has no room for, and the last-marked pool only what is left.
        assert_eq!(owned(&database, "first").await?, vec![100, 101]);
        assert_eq!(owned(&database, "plain").await?, vec![102, 103]);
        assert_eq!(owned(&database, "last").await?, vec![104]);

        // The first-marked pool at its max (two busy runners): its jobs
        // overflow to the unmarked pool, then to the last-marked one.
        sqlx::raw_sql(sqlx::AssertSqlSafe(pool_runners(
            "first", "busy", 2, "busy", true,
        )))
        .execute(&database)
        .await?;
        assert_eq!(owned(&database, "first").await?, Vec::<i64>::new());
        assert_eq!(owned(&database, "plain").await?, vec![100, 101]);
        assert_eq!(owned(&database, "last").await?, vec![102, 103, 104]);

        database.close().await;
        directory.close()?;
        Ok(())
    }

    #[tokio::test]
    async fn the_choose_tier_outranks_scope_and_scope_breaks_ties_within_a_tier()
    -> anyhow::Result<()> {
        // #310: a first-marked organization pool outranks an unmarked
        // repository pool; within one tier, repository pools still go first.
        let (directory, database) = ownership_fixture(&format!(
            "{}{}{}{}",
            org_pool("org", 0, 10),
            repository_pool("repo", 5, 10),
            choose_first("org"),
            shared_jobs(100..102),
        ))
        .await?;

        assert_eq!(owned(&database, "org").await?, vec![100, 101]);
        assert_eq!(owned(&database, "repo").await?, Vec::<i64>::new());

        sqlx::raw_sql(sqlx::AssertSqlSafe(choose_first("repo")))
            .execute(&database)
            .await?;
        assert_eq!(owned(&database, "repo").await?, vec![100, 101]);
        assert_eq!(owned(&database, "org").await?, Vec::<i64>::new());

        database.close().await;
        directory.close()?;
        Ok(())
    }

    #[tokio::test]
    async fn idle_runners_are_room_and_finished_runners_are_ignored() -> anyhow::Result<()> {
        // Max 3: one busy runner takes room; idle runners don't; runners that
        // were deleted or failed, even if last seen busy, don't either.
        let (directory, database) = ownership_fixture(&format!(
            "{}{}{}{}{}{}{}",
            org_pool("older", 1, 3),
            org_pool("newer", 2, 10),
            pool_runners("older", "busy", 1, "busy", true),
            pool_runners("older", "idle", 2, "online", false),
            pool_runners("older", "deleted", 2, "deleted", true),
            pool_runners("older", "failed", 1, "failed", true),
            shared_jobs(100..104),
        ))
        .await?;
        sqlx::raw_sql(
            "INSERT INTO runners (id,pool_id,target_repository_id,name,status,busy,deleted_at,created_at,updated_at)
              VALUES ('older-gone','older',10,'older-gone','busy',1,5,1,1);",
        )
        .execute(&database)
        .await?;

        assert_eq!(owned(&database, "older").await?, vec![100, 101]);
        assert_eq!(owned(&database, "newer").await?, vec![102, 103]);

        database.close().await;
        directory.close()?;
        Ok(())
    }

    #[tokio::test]
    async fn waiting_jobs_are_served_by_one_pool_that_can_start_a_runner() -> anyhow::Result<()> {
        let (directory, database) = ownership_fixture(&format!(
            "{}{}{}{}",
            org_pool("tripped", 1, 10),
            org_pool("open", 2, 10),
            shared_jobs(100..101),
            // Waiting, pending and requested jobs are waiting to start too.
            "INSERT INTO workflow_jobs (id,run_id,name,status,labels,html_url,created_at,updated_at)
              VALUES (101,20,'approval','waiting','[\"shared\"]','https://github.com/octo-org/gridops/actions/runs/20/job/101',2,2),
              (102,20,'later','requested','[\"shared\"]','https://github.com/octo-org/gridops/actions/runs/20/job/102',3,3),
              (103,20,'running','in_progress','[\"shared\"]','https://github.com/octo-org/gridops/actions/runs/20/job/103',4,4);"
        ))
        .await?;
        sqlx::raw_sql("UPDATE runner_pools SET provision_circuit_open=1 WHERE id='tripped';")
            .execute(&database)
            .await?;

        // The pool with an open circuit is passed over for display, and
        // scaling still sees only the plainly queued job, as it always did.
        let serving = waiting_job_ownership(&database).await?;
        assert_eq!(serving.len(), 3);
        assert!(
            serving.iter().all(|owner| owner.pool_id == "open"),
            "{serving:?}"
        );
        assert_eq!(assigned_queued_jobs(&database, "tripped").await?, 1);
        assert_eq!(assigned_queued_jobs(&database, "open").await?, 0);

        // With the only other pool tripped too, nobody serves the jobs.
        sqlx::raw_sql("UPDATE runner_pools SET provision_circuit_open=1 WHERE id='open';")
            .execute(&database)
            .await?;
        assert!(waiting_job_ownership(&database).await?.is_empty());

        database.close().await;
        directory.close()?;
        Ok(())
    }

    /// The pools are matched once for all jobs of a kind, so jobs that only look alike
    /// must not share a match: the same label asks for another run's runner in another
    /// run, and a repository's own pool serves no other repository (#486).
    #[tokio::test]
    async fn jobs_with_the_same_labels_are_matched_by_their_run_and_repository()
    -> anyhow::Result<()> {
        let job = |id: i64, run: i64, label: &str| {
            format!(
                "INSERT INTO workflow_jobs (id,run_id,name,status,labels,html_url,created_at,updated_at)
                  VALUES ({id},{run},'job-{id}','queued','[\"{label}\"]','https://github.com/octo-org/gridops/actions/runs/{run}/job/{id}',{id},{id});"
            )
        };
        let (directory, database) = ownership_fixture(&format!(
            "INSERT INTO workflow_runs (id,repository_id,workflow_name,run_number,event,status,head_sha,html_url,github_created_at,github_updated_at,created_at,updated_at)
              VALUES (21,10,'CI',2,'push','queued','abc','https://github.com/octo-org/gridops/actions/runs/21',1,1,1,1),
                     (22,11,'CI',1,'push','queued','abc','https://github.com/octo-org/other/actions/runs/22',1,1,1,1);
             {}{}{}{}{}{}{}{}",
            org_pool("everyone", 1, 10),
            repository_pool("own", 2, 10),
            job(100, 20, "shared"),
            job(101, 21, "shared"),
            job(102, 22, "shared"),
            job(103, 20, "shared--run-20"),
            job(104, 21, "shared--run-20"),
            job(105, 22, "shared--run-22"),
        ))
        .await?;

        let matching = waiting_job_pools(&database)
            .await?
            .into_iter()
            .map(|job| {
                let pools = job.matching.into_iter().map(|(pool, _)| pool);
                (job.job_id, pools.collect::<Vec<_>>())
            })
            .filter(|(_, pools)| !pools.is_empty())
            .collect::<Vec<_>>();
        let both = || vec!["own".to_owned(), "everyone".to_owned()];
        let everyone = || vec!["everyone".to_owned()];
        assert_eq!(
            matching,
            [
                (100, both()),
                (101, both()),
                (102, everyone()),
                (103, both()),
                (105, everyone()),
            ]
        );

        database.close().await;
        directory.close()?;
        Ok(())
    }

    #[tokio::test]
    async fn paused_and_manual_pools_never_own_queued_jobs() -> anyhow::Result<()> {
        let (directory, database) = ownership_fixture(&format!(
            "{}{}{}{}{}{}",
            org_pool("older", 1, 1),
            org_pool("paused", 2, 10),
            org_pool("manual", 3, 10),
            org_pool("newest", 4, 10),
            pool_runners("older", "busy", 1, "busy", true),
            shared_jobs(100..102),
        ))
        .await?;
        sqlx::raw_sql(
            "UPDATE runner_pools SET paused=1 WHERE id='paused';
             UPDATE runner_pools SET autoscaling_enabled=0 WHERE id='manual';",
        )
        .execute(&database)
        .await?;

        assert_eq!(owned(&database, "older").await?, Vec::<i64>::new());
        assert_eq!(owned(&database, "paused").await?, Vec::<i64>::new());
        assert_eq!(owned(&database, "manual").await?, Vec::<i64>::new());
        assert_eq!(owned(&database, "newest").await?, vec![100, 101]);

        // With the only other autoscaling pool paused too, the full pool keeps
        // the jobs rather than handing them to a pool that won't scale.
        sqlx::raw_sql("UPDATE runner_pools SET paused=1 WHERE id='newest';")
            .execute(&database)
            .await?;
        assert_eq!(owned(&database, "older").await?, vec![100, 101]);
        for pool in ["paused", "manual", "newest"] {
            assert_eq!(owned(&database, pool).await?, Vec::<i64>::new());
        }

        database.close().await;
        directory.close()?;
        Ok(())
    }

    #[tokio::test]
    async fn a_job_only_a_manual_pool_can_run_is_shown_under_it_but_never_scaled_for()
    -> anyhow::Result<()> {
        let (directory, database) = ownership_fixture(&format!(
            "{}{}{}{}",
            org_pool("paused", 1, 10),
            org_pool("manual", 2, 10),
            org_pool("tripped", 3, 10),
            shared_jobs(100..102),
        ))
        .await?;
        sqlx::raw_sql(
            "UPDATE runner_pools SET paused=1 WHERE id='paused';
             UPDATE runner_pools SET autoscaling_enabled=0 WHERE id='manual';
             UPDATE runner_pools SET provision_circuit_open=1 WHERE id='tripped';",
        )
        .execute(&database)
        .await?;

        let jobs = waiting_job_pools(&database).await?;
        assert_eq!(jobs.len(), 2);
        for job in &jobs {
            assert_eq!(
                job.owner,
                Some(WaitingJobOwner::Manual {
                    job_id: job.job_id,
                    pool_id: "manual".into()
                })
            );
            assert_eq!(
                job.matching,
                vec![
                    ("paused".into(), PoolStanding::Paused),
                    ("manual".into(), PoolStanding::Manual),
                    ("tripped".into(), PoolStanding::CircuitOpen),
                ]
            );
        }
        // Nothing starts a runner for them: no autoscaling owner for display,
        // and the scaler still counts them only for the tripped pool.
        assert!(waiting_job_ownership(&database).await?.is_empty());
        assert_eq!(owned(&database, "manual").await?, Vec::<i64>::new());
        assert_eq!(owned(&database, "tripped").await?, vec![100, 101]);

        // An autoscaling pool that can start a runner takes them from the
        // manual pool.
        sqlx::raw_sql("UPDATE runner_pools SET provision_circuit_open=0 WHERE id='tripped';")
            .execute(&database)
            .await?;
        let owners = waiting_job_pools(&database)
            .await?
            .into_iter()
            .filter_map(|job| job.owner)
            .collect::<Vec<_>>();
        assert_eq!(owners.len(), 2);
        assert!(
            owners
                .iter()
                .all(|owner| matches!(owner, WaitingJobOwner::Scaling(_))
                    && owner.pool_id() == "tripped"),
            "{owners:?}"
        );

        database.close().await;
        directory.close()?;
        Ok(())
    }

    #[tokio::test]
    async fn every_queued_job_has_exactly_one_owner() -> anyhow::Result<()> {
        // Pools created at the same time are ordered by id.
        let (directory, database) = ownership_fixture(&format!(
            "{}{}{}{}{}{}{}",
            org_pool("pool-c", 1, 10),
            org_pool("pool-a", 1, 2),
            org_pool("pool-b", 1, 3),
            pool_runners("pool-a", "busy", 1, "busy", true),
            pool_runners("pool-b", "busy", 1, "busy", true),
            pool_runners("pool-b", "idle", 1, "idle", false),
            shared_jobs(100..106),
        ))
        .await?;

        let a = owned(&database, "pool-a").await?;
        let b = owned(&database, "pool-b").await?;
        let c = owned(&database, "pool-c").await?;
        assert_eq!(a, vec![100]);
        assert_eq!(b, vec![101, 102]);
        assert_eq!(c, vec![103, 104, 105]);
        let mut all = [a, b, c].concat();
        all.sort_unstable();
        assert_eq!(all, (100..106).collect::<Vec<_>>());

        database.close().await;
        directory.close()?;
        Ok(())
    }

    #[tokio::test]
    async fn repository_capacity_counts_the_jobs_the_pool_owns() -> anyhow::Result<()> {
        // A full repository pool passes its jobs on; the next repository pool
        // must then aim its runners at the repository those jobs are in.
        let (directory, database) = ownership_fixture(&format!(
            "{}{}{}{}",
            repository_pool("older", 1, 1),
            repository_pool("newer", 2, 10),
            pool_runners("older", "busy", 1, "busy", true),
            shared_jobs(100..102),
        ))
        .await?;
        sqlx::raw_sql(
            "INSERT INTO runner_pool_repositories (pool_id,repository_id,created_at) VALUES ('newer',11,0);",
        )
        .execute(&database)
        .await?;

        let older = repository_capacities(&database, "older").await?;
        assert_eq!(older.iter().map(|capacity| capacity.queued).sum::<i64>(), 0);
        let newer = repository_capacities(&database, "newer").await?;
        let queued = |repository_id: i64| {
            newer
                .iter()
                .find(|capacity| capacity.repository_id == repository_id)
                .map(|capacity| capacity.queued)
        };
        assert_eq!((queued(10), queued(11)), (Some(2), Some(0)));
        let target = next_runner_repository(&database, "newer", 1)
            .await?
            .map(|capacity| capacity.repository_id);
        assert_eq!(target, Some(10));

        database.close().await;
        directory.close()?;
        Ok(())
    }
}

#[cfg(test)]
#[path = "autoscaling_gitlab_tests.rs"]
mod gitlab_tests;

#[cfg(test)]
#[path = "autoscaling_per_run_plan_tests.rs"]
mod per_run_plan_tests;
