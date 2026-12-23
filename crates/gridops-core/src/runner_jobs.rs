//! What a job, or a machine that is lost, says about a runner, as SQL shared by
//! everything that asks: whether an open job holds the runner (#421), and
//! whether its machine can still be asked about it (#422).

/// SQL: an open job (not `completed`) names the `runners` row `$runner`, by
/// its name, its GitHub id or its `current_job_id`. This is the one place that
/// says what "a job holds this runner" means; the withholding of a placement's
/// cleanup while it runs a job uses it
/// ([`issue_command`](crate::fleet::placement::issue_command), #421). `$index` is the empty string or ` INDEXED BY <index>` for the read of
/// `workflow_jobs`, and `$of_its_run` is the empty string or a condition that
/// ends in `AND `, for a runner that can take the jobs of one run only.
#[macro_export]
macro_rules! open_job_names_runner {
    ($index:literal, $of_its_run:expr, $runner:literal) => {
        concat!(
            "EXISTS (SELECT 1 FROM workflow_jobs taken",
            $index,
            " WHERE ",
            $of_its_run,
            "taken.status<>'completed' AND (taken.runner_name=",
            $runner,
            ".name OR taken.runner_id=",
            $runner,
            ".github_runner_id OR taken.id=",
            $runner,
            ".current_job_id))"
        )
    };
}

/// SQL: an open job names the `runners` row `$runner`
/// ([`open_job_names_runner!`](crate::open_job_names_runner)), and nobody ordered
/// the runner to stop, so its machine is not asked to clean it up (#421).
///
/// Somebody who deletes or rebuilds a runner in the console or through the API,
/// or deletes its pool, orders it to stop, job or no job. The API marks the
/// runner's `Runner deleted` event `ordered` for these, and only these; pausing,
/// scaling or reconciling a pool removes runners too, without the mark. Found by
/// `runner_events_runner_idx (runner_id,event,…)`. Binds nothing.
#[macro_export]
macro_rules! open_job_keeps_runner {
    ($runner:literal) => {
        concat!(
            "(NOT EXISTS (SELECT 1 FROM runner_events told
                WHERE told.runner_id=",
            $runner,
            ".id AND told.event='Runner deleted'
                  AND json_extract(told.metadata,'$.ordered')=1) AND ",
            $crate::open_job_names_runner!(
                " INDEXED BY workflow_jobs_open_created_idx",
                "",
                $runner
            ),
            ")"
        )
    };
}

/// SQL: what an update of `workflow_jobs` from GitHub's word sets `updated_at`
/// to, for a statement `INSERT … ON CONFLICT(id) DO UPDATE SET …`. For a queued
/// job that is when `GridOps` learned that it is queued, whatever GitHub's own
/// times say: the row is new then, or had another status, as while the job
/// waited for an approval. A report that only repeats it leaves the time, or a
/// sync would make the job new again each minute; it replaces one that is
/// missing or still to come, which would be no better later. Every other status
/// is stamped with each report, as before. Read by
/// [`job_newly_queued!`](crate::job_newly_queued); nothing else reads the column
/// of a queued job. Binds nothing.
#[macro_export]
macro_rules! job_reported_at {
    () => {
        "CASE WHEN workflow_jobs.status='queued' AND excluded.status='queued'
                AND workflow_jobs.updated_at BETWEEN 1 AND excluded.updated_at
              THEN workflow_jobs.updated_at ELSE excluded.updated_at END"
    };
}

/// SQL: the queued `workflow_jobs` row `$job` was not yet known to be queued at
/// `$before` ([`job_reported_at!`](crate::job_reported_at)). Without a time, or
/// with one still to come, it counts as new. `$before` is a bind or an
/// expression.
#[macro_export]
macro_rules! job_newly_queued {
    ($job:literal, $before:literal) => {
        concat!(
            "(COALESCE(",
            $job,
            ".updated_at,0)<=0 OR ",
            $job,
            ".updated_at>",
            $before,
            ")"
        )
    };
}

/// SQL, to go after `FROM` or `CROSS JOIN`: the queued jobs `wj` that the plain
/// GitHub runner `r` could take, up to and with the conditions of `WHERE`. GitHub
/// may have given it any of them already, and show the job as queued still
/// (#405). A job is one of them when it waits in a repository the runner serves
/// (its own or, for an organization's runner, any of the pool's installation)
/// and the runner's pool runs it on the runner's system, by the labels the pool
/// is given jobs by ([`pool_runs_job_on_runners_system!`](crate::pool_runs_job_on_runners_system)).
///
/// Not among them are a job held for an approval (`waiting`), one that asks only
/// for a label the pool doesn't carry (a GitHub-hosted one), one that asks for
/// an architecture other than the runner's own (`x64`, `arm64`), which another
/// platform of the pool runs, and one that asks for its own run's label, which
/// only a runner registered for that run can take (#409).
///
/// The open jobs lead (`CROSS JOIN` keeps that order), through their partial
/// index: they are few, while an organization's runs are not. Binds what
/// `pool_runs_job_on_runners_system!` does.
#[macro_export]
macro_rules! queued_jobs_runner_could_take {
    () => {
        concat!(
            "workflow_jobs wj INDEXED BY workflow_jobs_open_created_idx
               CROSS JOIN workflow_runs run ON run.id=wj.run_id
               CROSS JOIN repositories repo ON repo.id=run.repository_id
              WHERE wj.status<>'completed' AND wj.status='queued' AND run.status!='completed'
                AND CASE WHEN r.target_repository_id IS NULL
                      THEN repo.installation_id=(SELECT pool.installation_id FROM runner_pools pool WHERE pool.id=r.pool_id)
                      ELSE repo.id=r.target_repository_id END
                AND ",
            $crate::pool_runs_job_on_runners_system!("r"),
            "
                AND NOT EXISTS (SELECT 1 FROM json_each(wj.labels) asked WHERE ",
            $crate::own_run_label!("wj", "CAST(asked.value AS TEXT)"),
            ")
                AND NOT EXISTS (SELECT 1 FROM json_each(wj.labels) asked
                     WHERE lower(CAST(asked.value AS TEXT)) IN ('x64','arm64','arm','x86')
                       AND lower(CAST(asked.value AS TEXT))<>COALESCE((
                           SELECT lower(profile.architecture)
                             FROM workload_intents mine
                             JOIN pool_execution_profiles profile ON profile.id=mine.profile_id
                            WHERE mine.workload_id=r.id),lower(r.architecture),lower(CAST(asked.value AS TEXT))))"
        )
    };
}

/// SQL: the placement `$placement` (an alias of `workload_placements`) of the
/// machine `$host` (an alias of `fleet_hosts`) can no longer be asked about its
/// runner: the machine has not been heard from for the queue timeout, or the
/// placement belongs to an earlier epoch of it (it was recovered or
/// re-enrolled, so no command reaches the placement any more). So the
/// administrator's repair of a lost `running` placement (#422) never says
/// "lost" about a machine that is heard from.
/// Binds nothing.
#[macro_export]
macro_rules! placement_out_of_sight {
    ($placement:literal, $host:literal) => {
        concat!(
            "(",
            $placement,
            ".host_epoch<>",
            $host,
            ".epoch OR COALESCE(",
            $host,
            ".last_heartbeat_at,0)<unixepoch()*1000-",
            $crate::queue_timeout_millis!(),
            ")"
        )
    };
}
