//! When a runner is idle for certain (#405): removing it kills no job and
//! interrupts no start.

/// SQL: `runners` row `$runner` is idle for certain, so removing it kills no
/// job and interrupts no start. Every condition is needed, because GitHub may
/// show a runner as not busy for a while after it accepted a job:
///
/// - it is `online` or `idle` and not busy: a `starting` runner is connecting;
/// - it connected before `$before`, whenever it was started. `registered_at`
///   is when its container or process was first seen running, the closest
///   `GridOps` knows to when it began to listen;
/// - no open job names it, by name, GitHub id or `current_job_id`
///   ([`open_job_names_runner!`](crate::open_job_names_runner)). Any open job
///   may name any plain runner, so the open jobs are read through their partial
///   index, which the statement names so that a different plan cannot scan the
///   finished ones. A runner registered for one run (`for_a_run`, #409) can take
///   that run's jobs only, so only those count, and the run's index finds them.
///
/// What none of these can show is a job GitHub gave the runner that `GridOps`
/// has not heard of. GitHub then refuses to remove the runner, and it is kept.
/// `$before` is a bind or an expression.
#[macro_export]
macro_rules! runner_is_settled_idle {
    ($runner:literal, $before:literal) => {
        $crate::runner_is_settled_idle!(
            @jobs " INDEXED BY workflow_jobs_open_created_idx",
            "",
            $runner,
            $before
        )
    };
    (for_a_run $runner:literal, $before:literal) => {
        $crate::runner_is_settled_idle!(
            @jobs "",
            concat!("taken.run_id=", $runner, ".target_run_id AND "),
            $runner,
            $before
        )
    };
    (@jobs $index:literal, $of_its_run:expr, $runner:literal, $before:literal) => {
        concat!(
            "(",
            $runner,
            ".status IN ('online','idle') AND ",
            $runner,
            ".busy=0 AND ",
            $runner,
            ".deleted_at IS NULL AND COALESCE(",
            $runner,
            ".registered_at,",
            $runner,
            ".updated_at)<=",
            $before,
            " AND NOT ",
            $crate::open_job_names_runner!($index, $of_its_run, $runner),
            ")"
        )
    };
}

/// Those of the online or idle runners, not busy, in the JSON array `?1` that
/// an open job names, though their own rows may not say they are busy yet.
/// Built from [`runner_is_settled_idle!`](crate::runner_is_settled_idle), so
/// there is one rule for "an open job names this runner": bind `?2` as
/// `i64::MAX`, so that no runner is too new, and what is left unsettled is what
/// a job names.
pub const RUNNERS_WITH_AN_OPEN_JOB: &str = concat!(
    "SELECT runner.id FROM runners runner
      WHERE runner.id IN (SELECT value FROM json_each(?1))
        AND runner.status IN ('online','idle') AND runner.busy=0 AND runner.deleted_at IS NULL
        AND NOT ",
    crate::runner_is_settled_idle!("runner", "?2")
);
