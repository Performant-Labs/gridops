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
