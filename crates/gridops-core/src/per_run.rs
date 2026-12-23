//! Runners registered for one workflow run (#409).
//!
//! A job may ask for `<pool label>--run-<its run id>`. `GridOps` matches the
//! part before the last `--run-` as it matches a plain label, and registers a
//! runner with that one label besides GitHub's system labels, so GitHub can
//! give the runner only to that run's jobs.
//!
//! This module is the one place that says what such a label is
//! ([`parse_run_label`], [`requested_labels`] and, in SQL,
//! [`own_run_label!`](crate::own_run_label)), whether a run still needs a
//! runner ([`run_needs_runner!`](crate::run_needs_runner)) and whether an idle
//! runner may be removed ([`runner_is_settled_idle!`](crate::runner_is_settled_idle)).
//! `testdata/per-run-labels.json` holds the cases every matcher is tested on.

use sqlx::SqlitePool;

use crate::is_runner_system_label;

/// What separates the pool's label from the run id.
const SEPARATOR: &str = "--run-";

/// A label of the form `<pool label>--run-<run id>`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RunLabel<'a> {
    pub pool_label: &'a str,
    pub run_id: i64,
}

/// Splits a run label at its last `--run-`, ignoring case. `None` for any
/// other label: nothing before the separator, or after it anything but a
/// decimal number without leading zeros that fits a run id.
pub fn parse_run_label(label: &str) -> Option<RunLabel<'_>> {
    // Lowering ASCII keeps every byte where it was.
    let at = label.to_ascii_lowercase().rfind(SEPARATOR)?;
    let (pool_label, number) = (&label[..at], &label[at + SEPARATOR.len()..]);
    if pool_label.is_empty()
        || !number.bytes().all(|byte| byte.is_ascii_digit())
        || (number.len() > 1 && number.starts_with('0'))
    {
        return None;
    }
    Some(RunLabel {
        pool_label,
        run_id: number.parse().ok()?,
    })
}

/// What a job asks a pool for.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RequestedLabels {
    /// The labels to match against a pool: the job's own, with its run's label
    /// replaced by the pool label in it.
    pub pool_labels: Vec<String>,
    /// The run label as the job spells it: its runner is registered with this
    /// label only. `None` when a plain runner serves the job.
    pub run_label: Option<String>,
}

/// Reads the labels of a job of run `run_id`. A run label counts only when its
/// number is that run's and it is the job's only label besides GitHub's system
/// labels, since the runner would carry no other. Otherwise it stays the
/// ordinary label it looks like, which no pool has, so the job is shown with a
/// missing label.
pub fn requested_labels(labels: &[String], run_id: i64) -> RequestedLabels {
    let mut own = labels.iter().filter(|label| !is_runner_system_label(label));
    let run = own.next().and_then(|label| {
        let run = parse_run_label(label).filter(|run| run.run_id == run_id)?;
        own.all(|other| other.eq_ignore_ascii_case(label))
            .then_some((label, run))
    });
    let Some((run_label, run)) = run else {
        return RequestedLabels {
            pool_labels: labels.to_vec(),
            run_label: None,
        };
    };
    RequestedLabels {
        pool_labels: labels
            .iter()
            .map(|label| {
                if label.eq_ignore_ascii_case(run_label) {
                    run.pool_label.to_owned()
                } else {
                    label.clone()
                }
            })
            .collect(),
        run_label: Some(run_label.clone()),
    }
}

/// SQL: `workflow_jobs` row `$job` asks for `$label` and, besides it, for
/// GitHub's system labels only. Binds nothing.
#[macro_export]
macro_rules! asks_only_for {
    ($job:literal, $label:literal) => {
        concat!(
            "(EXISTS (SELECT 1 FROM json_each(",
            $job,
            ".labels) asked_label WHERE lower(CAST(asked_label.value AS TEXT))=lower(",
            $label,
            ")) AND NOT EXISTS (SELECT 1 FROM json_each(",
            $job,
            ".labels) other_label WHERE lower(CAST(other_label.value AS TEXT)) NOT IN
                ('self-hosted','linux','macos','windows','x64','arm64','arm','x86',lower(",
            $label,
            "))))"
        )
    };
}

/// SQL: `$label`, one of the labels of `workflow_jobs` row `$job`, is the
/// label of the job's own run as [`requested_labels`] reads it. A run id is
/// written without leading zeros and has only digits, so a label that ends in
/// `--run-` and the job's run id has its last `--run-` there. Binds nothing.
#[macro_export]
macro_rules! own_run_label {
    ($job:literal, $label:literal) => {
        concat!(
            "(length(",
            $label,
            ")>length('--run-'||",
            $job,
            ".run_id) AND substr(lower(",
            $label,
            "),-length('--run-'||",
            $job,
            ".run_id))='--run-'||",
            $job,
            ".run_id AND ",
            $crate::asks_only_for!($job, $label),
            ")"
        )
    };
}

/// SQL: `runners` row `$runner` is placed on a machine that has not been heard
/// from for the queue timeout ([`queue_timeout_millis!`](crate::queue_timeout_millis)),
/// so nobody can say whether it will ever take a job. Binds nothing.
#[macro_export]
macro_rules! on_a_silent_machine {
    ($runner:literal) => {
        concat!(
            "EXISTS (SELECT 1 FROM workload_placements silent_placement
               JOIN fleet_hosts silent_host ON silent_host.id=silent_placement.host_id
              WHERE silent_placement.workload_id=",
            $runner,
            ".id AND COALESCE(silent_host.last_heartbeat_at,0)<unixepoch()*1000-",
            $crate::queue_timeout_millis!(),
            ")"
        )
    };
}

/// SQL: the placement `$placement` (an alias of `workload_placements`) of the
/// machine `$host` (an alias of `fleet_hosts`) can no longer be asked about its
/// runner: the machine has not been heard from for the queue timeout, or the
/// placement belongs to an earlier epoch of it (it was recovered or
/// re-enrolled, so no command reaches the placement any more). The silence is
/// [`on_a_silent_machine!`](crate::on_a_silent_machine)'s test, written over
/// a host row, and the epoch is the other way a runner is lost sight of, so that the administrator's repair of a lost `running`
/// placement (#422) never says "lost" about a machine that is heard from.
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

/// SQL: `runners` row `$runner`, registered for one run, is on the way for a job
/// of it: recorded, not deleted, without a job yet, and not on a machine that
/// went silent. Everything that asks whether a job still needs a runner uses
/// this, so a runner that stops counting stops counting everywhere. It keeps
/// its place in its own pool all the same. Binds nothing.
#[macro_export]
macro_rules! run_runner_on_the_way {
    ($runner:literal) => {
        concat!(
            "(",
            $runner,
            ".status IN ('starting','online','idle') AND ",
            $runner,
            ".busy=0 AND ",
            $runner,
            ".deleted_at IS NULL AND NOT ",
            $crate::on_a_silent_machine!($runner),
            ")"
        )
    };
}

/// SQL: run `$run` has more jobs waiting for `$label` than runners with that
/// label on the way ([`run_runner_on_the_way!`](crate::run_runner_on_the_way)),
/// over every pool and machine. Both sides count by label: a run may ask for two pools'
/// labels, and a runner carries one. Spliced into the statements that record
/// a runner, so that two passes, pools or processes never start one too many
/// between them: `SQLite` runs one write at a time. Binds nothing.
#[macro_export]
macro_rules! run_needs_runner {
    ($run:literal, $label:literal) => {
        concat!(
            "((SELECT COUNT(*) FROM workflow_jobs waiting_job
                 JOIN workflow_runs waiting_run ON waiting_run.id=waiting_job.run_id
                WHERE waiting_job.run_id=",
            $run,
            " AND waiting_job.status='queued' AND waiting_run.status!='completed' AND ",
            $crate::asks_only_for!("waiting_job", $label),
            ") > (SELECT COUNT(*) FROM runners coming WHERE coming.target_run_id=",
            $run,
            " AND ",
            $crate::run_runner_on_the_way!("coming"),
            " AND lower(coming.target_run_label)=lower(",
            $label,
            ")))"
        )
    };
}

/// SQL: `runners` row `$runner` is idle for certain, so removing it kills no
/// job and interrupts no start. Every condition is needed, because GitHub may
/// show a runner as not busy for a while after it accepted a job (#405):
///
/// - it is `online` or `idle` and not busy: a `starting` runner is connecting;
/// - it connected before `$before`, whenever it was started. `registered_at`
///   is when its container or process was first seen running, the closest
///   `GridOps` knows to when it began to listen;
/// - no open job names it, by name, GitHub id or `current_job_id`. For a runner
///   of one run (`for_a_run`) only that run's jobs count, since it can take no
///   other, and they are found by the run's index; for a `plain` runner every
///   open job does, read through the partial index of open jobs, which the
///   statement names so that a different plan cannot scan the finished ones.
///
/// What none of these can show is a job GitHub gave the runner that `GridOps`
/// has not heard of. GitHub then refuses to remove the runner, and it is kept.
/// `$before` is a bind or an expression.
#[macro_export]
macro_rules! runner_is_settled_idle {
    (plain $runner:literal, $before:literal) => {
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
            " AND NOT EXISTS (SELECT 1 FROM workflow_jobs taken",
            $index,
            " WHERE ",
            $of_its_run,
            "taken.status<>'completed' AND (taken.runner_name=",
            $runner,
            ".name OR taken.runner_id=",
            $runner,
            ".github_runner_id OR taken.id=",
            $runner,
            ".current_job_id)))"
        )
    };
}

/// SQL: the run of the `runners` row `runner` has a job waiting for the runner's
/// label, or had one after `$since`. When a job stopped waiting is read from
/// its own times (it started, or it ended without starting), not from
/// `updated_at`, which every sync renews. A queued job of a finished run waits
/// for nothing. `$since` is a bind or an expression.
macro_rules! run_wants_runner {
    ($since:literal) => {
        concat!(
            "EXISTS (SELECT 1 FROM workflow_jobs asking
               JOIN workflow_runs asking_run ON asking_run.id=asking.run_id
              WHERE asking.run_id=runner.target_run_id AND CASE asking.status
                WHEN 'queued' THEN asking_run.status!='completed'
                  OR COALESCE(asking_run.completed_at,asking_run.updated_at)>",
            $since,
            " WHEN 'in_progress' THEN COALESCE(asking.started_at,asking.created_at)>",
            $since,
            " WHEN 'completed' THEN MAX(COALESCE(asking.started_at,0),
                  COALESCE(asking.completed_at,asking.updated_at))>",
            $since,
            " ELSE 0 END AND ",
            $crate::asks_only_for!("asking", "runner.target_run_label"),
            ")"
        )
    };
}

/// Whether run `?1` needs another runner with label `?2`
/// ([`run_needs_runner!`](crate::run_needs_runner)).
pub const RUN_NEEDS_RUNNER: &str = concat!(
    "SELECT ",
    crate::run_needs_runner!("wanted.run_id", "wanted.label"),
    " FROM (SELECT ?1 AS run_id,?2 AS label) wanted"
);

/// The runners on the way for the runs in the JSON array `?1`, by run, label
/// (lower case) and pool.
pub const RUNNERS_ON_THE_WAY: &str = concat!(
    "SELECT target_run_id,lower(target_run_label),pool_id,COUNT(*)
       FROM runners
      WHERE target_run_id IN (SELECT value FROM json_each(?1)) AND ",
    crate::run_runner_on_the_way!("runners"),
    " GROUP BY 1,2,3"
);

/// The per-run runners of pool `?1` that are idle for certain and connected by
/// `?2`, each with whether to keep it: it connected after `?3`, or its run had
/// a job waiting for its label after that.
pub const SETTLED_RUN_RUNNERS: &str = concat!(
    "SELECT runner.id,(COALESCE(runner.registered_at,runner.updated_at)>?3 OR ",
    run_wants_runner!("?3"),
    ") AS wanted FROM runners runner
      WHERE runner.pool_id=?1 AND runner.target_run_id IS NOT NULL AND ",
    crate::runner_is_settled_idle!(for_a_run "runner", "?2")
);

/// The start requests of pool `?1` that wait for a machine, for a run with no
/// job waiting for the runner's label since `?2`. Nothing of such a runner is
/// registered or connecting.
pub const UNWANTED_RUN_STARTS: &str = concat!(
    "SELECT intent.id FROM workload_intents intent
       JOIN runners runner ON runner.id=intent.workload_id
      WHERE intent.status='queued' AND intent.pool_id=?1 AND runner.status='starting'
        AND runner.target_run_id IS NOT NULL AND NOT ",
    run_wants_runner!("?2")
);

/// The start requests of pool `?1` that wait for a machine for a runner of one
/// run, each with its platform.
pub const QUEUED_RUN_STARTS: &str =
    "SELECT intent.id,intent.profile_id FROM workload_intents intent
   JOIN runners runner ON runner.id=intent.workload_id
  WHERE intent.status='queued' AND intent.pool_id=?1 AND runner.target_run_id IS NOT NULL";

/// Those of the plain runners in the JSON array `?1` that are idle for certain
/// and connected by `?2`.
pub const SETTLED_RUNNERS: &str = concat!(
    "SELECT runner.id FROM runners runner
      WHERE runner.id IN (SELECT value FROM json_each(?1)) AND ",
    crate::runner_is_settled_idle!(plain "runner", "?2")
);

/// Whether run `run_id` has more jobs waiting for `label` than runners with it
/// on the way. The statement that records the runner asks again.
///
/// # Errors
/// The read failed.
pub async fn run_needs_runner(
    database: &SqlitePool,
    run_id: i64,
    label: &str,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(RUN_NEEDS_RUNNER)
        .bind(run_id)
        .bind(label)
        .fetch_one(database)
        .await
}
