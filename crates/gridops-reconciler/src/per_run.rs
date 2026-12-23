//! Runners registered for one workflow run (#409), in a pass: how they share a
//! pool with its plain runners, and when they are removed.
//!
//! A per-run runner is started for a waiting job and is of no use to any other
//! run. So it is never one of a pool's minimum, never kept warm, and leaves by
//! its own clean-up ([`clean_up`]) instead of the rules that shrink a pool.
//! What a run still needs, and the test that makes a removal safe, are in
//! `gridops_core::per_run`.

use anyhow::{Context as _, Result};
use gridops_core::{
    PoolDemand, RepositoryCapacity, RunTarget, RunnerPurpose,
    fleet::FleetService,
    now_millis,
    per_run::{SETTLED_RUN_RUNNERS, SETTLED_RUNNERS, UNWANTED_RUN_STARTS},
};
use serde_json::json;

use super::{
    ManagerView, Pool, ProvisionAttempt, Reconciler, RunStart, Runner, active_status, builtin_host,
    cleanup_unrecorded_manager_runner, delete_runner, run_start, runners, system_event,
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
    count(
        runners
            .iter()
            .filter(|runner| is_for_a_run(runner) && active_status(&runner.status)),
    )
}

fn count<T>(items: impl Iterator<Item = T>) -> i64 {
    i64::try_from(items.count()).unwrap_or(i64::MAX)
}

/// The pool with its desired count reduced to its plain runners.
///
/// A pool's stored count covers all its runners: the last pass left it with
/// the per-run runners it had (`before`), and a job event since may have
/// raised it for the per-run jobs that now want a runner. Neither share may
/// become plain runners once the runs are done. Existing plain runners and the
/// pool's minimum stay counted. A pool no run uses is left exactly as it is.
pub(super) async fn plain_share(
    app: &Reconciler,
    pool: &Pool,
    before: i64,
    demand: &PoolDemand,
    plain: &[Runner],
) -> Result<Pool> {
    let mut pool = pool.clone();
    if before == 0 && demand.run_runners == 0 {
        return Ok(pool);
    }
    let left = (pool.desired_count - before).max(0);
    let active = count(plain.iter().filter(|runner| active_status(&runner.status)));
    let desired = (left - demand.wanted_for_runs())
        .max(active.min(left))
        .max(pool.min_count)
        .min(pool.max_count);
    store_desired_count(app, &pool.id, pool.desired_count, desired).await?;
    pool.desired_count = desired;
    Ok(pool)
}

/// Changes a pool's desired count `from` one value to another, unless someone
/// else changed it meanwhile: the next pass then starts from theirs.
pub(super) async fn store_desired_count(
    app: &Reconciler,
    pool_id: &str,
    from: i64,
    desired: i64,
) -> Result<()> {
    if desired == from {
        return Ok(());
    }
    sqlx::query(
        "UPDATE runner_pools SET desired_count=?,updated_at=? WHERE id=? AND desired_count=? AND state!='deleting'",
    )
    .bind(desired)
    .bind(now_millis())
    .bind(pool_id)
    .bind(from)
    .execute(&app.database)
    .await?;
    Ok(())
}

/// What the pool's next runners are for, in order: the jobs that wait, as the
/// pool serves them, then the plain runners its desired count asks for
/// besides. `plain_missing` bounds the plain ones.
pub(super) fn starts(demand: &PoolDemand, plain_missing: usize) -> Vec<RunnerPurpose> {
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
    starts
}

/// Why no runner was recorded: its run needs none after all (another pass or
/// pool started it first), or the pool is being deleted (#402).
pub(super) async fn not_recorded(
    app: &Reconciler,
    pool_id: &str,
    run: Option<&RunTarget>,
) -> Result<ProvisionAttempt> {
    let pool_stays: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM runner_pools WHERE id=? AND state!='deleting')",
    )
    .bind(pool_id)
    .fetch_one(&app.database)
    .await?;
    Ok(if run.is_some() && pool_stays {
        ProvisionAttempt::NoDemand
    } else {
        ProvisionAttempt::PoolDeleting
    })
}

/// The repository a run's runner is registered in, for a pool of repositories.
pub(super) async fn repository(app: &Reconciler, run: &RunTarget) -> Result<RepositoryCapacity> {
    let (repository_id, installation_id, owner, name) =
        sqlx::query_as("SELECT id,installation_id,owner,name FROM repositories WHERE id=?")
            .bind(run.repository_id)
            .fetch_optional(&app.database)
            .await?
            .context("the run's repository is missing")?;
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
///   has no waiting job.
/// - An idle runner goes once its run has had no waiting job for
///   [`GRACE_MILLIS`]. With the pool's setting off there is no clean-up, but
///   no runner may hold a place for ever either, so it goes after the pool's
///   idle timeout, whatever the pool's other runners do.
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

    let mut removed = 0;
    let settled: Vec<(String, bool)> = sqlx::query_as(SETTLED_RUN_RUNNERS)
        .bind(&pool.id)
        .bind(now - GRACE_MILLIS)
        .bind(now - idle_for)
        .fetch_all(&app.database)
        .await?;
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

/// Makes one place in a full pool for the next of `starts`, and answers whether
/// it did. A warm plain runner is given up only while a run among them can get
/// its runner now ([`make_room`]): one that can't would leave the place empty,
/// and the warm runner would come back only to be given up again. The runs that
/// can't are added to `done`, what this pass starts no more of.
pub(super) async fn make_place(
    app: &Reconciler,
    view: &ManagerView,
    pool: &Pool,
    builtin_enabled: bool,
    demand: &PoolDemand,
    starts: &[RunnerPurpose],
    done: &mut Vec<RunnerPurpose>,
) -> Result<bool> {
    if demand.spare_plain.is_empty() {
        return Ok(false);
    }
    for purpose in starts {
        let RunnerPurpose::Run(run) = purpose else {
            continue;
        };
        if done.contains(purpose) {
            continue;
        }
        match run_start(app, view, pool, builtin_enabled, run).await? {
            RunStart::Possible => {
                return Ok(make_room(app, view, pool, demand, None, 1).await? > 0);
            }
            // The pass starts nothing after it, so a place would stay empty.
            RunStart::HeldBack => return Ok(false),
            RunStart::Impossible => done.push(purpose.clone()),
        }
    }
    Ok(false)
}

/// Removes up to `wanted` idle plain runners that no waiting job needs, so that
/// a run's runner can have the place, and answers how many. Only a run's own
/// runner can take its jobs, so without this a pool full of idle plain runners
/// would leave them waiting. With `provider`, only that provider's runners on
/// the built-in host are considered.
pub(super) async fn make_room(
    app: &Reconciler,
    view: &ManagerView,
    pool: &Pool,
    demand: &PoolDemand,
    provider: Option<&str>,
    wanted: usize,
) -> Result<usize> {
    if wanted == 0 || demand.spare_plain.is_empty() {
        return Ok(0);
    }
    let settled: Vec<String> = sqlx::query_scalar(SETTLED_RUNNERS)
        .bind(serde_json::to_string(&demand.spare_plain)?)
        .bind(now_millis() - GRACE_MILLIS)
        .fetch_all(&app.database)
        .await?;
    let mut removed = 0;
    for runner in runners(app, &pool.id).await?.iter().filter(|runner| {
        settled.contains(&runner.id)
            && runner.ci_platform == "github"
            && provider.is_none_or(|provider| !runner.fleet && runner.provider == provider)
    }) {
        if removed == wanted {
            break;
        }
        if delete_runner(app, view, pool, runner).await? {
            removed += 1;
        }
    }
    Ok(removed)
}
