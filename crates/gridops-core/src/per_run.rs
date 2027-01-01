//! Runners registered for one workflow run (#409).
//!
//! A job may ask for `<pool label>--run-<its run id>`. `GridOps` matches the
//! part before the last `--run-` as it matches a plain label, and registers a
//! runner with that one label besides GitHub's system labels, so GitHub can
//! give the runner only to that run's jobs.
//!
//! This module is the one place that says what such a label is
//! ([`parse_run_label`], [`requested_labels`] and, in SQL,
//! [`own_run_label!`](crate::own_run_label)) and whether a run still needs a
//! runner ([`run_needs_runner!`](crate::run_needs_runner)). Whether an idle
//! runner may be removed is said in `idle_runner`
//! ([`runner_is_settled_idle!`](crate::runner_is_settled_idle)).
//! `testdata/per-run-labels.json` holds the cases every matcher is tested on.
//!
//! It is also the one place that asks for heartbeats, epochs and proof to say
//! what a runner nobody can hear of counts for. A runner covers its run only
//! while `GridOps` can still hear of it
//! ([`runner_out_of_sight!`](crate::runner_out_of_sight)). It holds its pool's
//! place until its machine proves it gone, whatever became of its row
//! ([`unsettled_without_row!`](crate::unsettled_without_row)). And a place that
//! has been unusable for ten minutes ([`stuck!`](crate::stuck)) attracts no more
//! per-run jobs. `docs/per-run-runners.md` has the rule in full.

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

/// SQL: `runners` row `$runner` is in service: not deleted, and in a status that
/// counts as one of its pool's runners. Binds nothing.
#[macro_export]
macro_rules! runner_in_service {
    ($runner:literal) => {
        concat!(
            "(",
            $runner,
            ".deleted_at IS NULL AND ",
            $runner,
            ".status IN ('starting','online','idle','busy','paused','stopped'))"
        )
    };
}

/// SQL: `fleet_hosts` row `$host` has not been heard from for `$millis`. Only a
/// heartbeat counts, and it is timed by the server's clock. Binds nothing.
#[macro_export]
macro_rules! machine_unheard_for {
    ($host:literal, $millis:expr) => {
        concat!(
            "COALESCE(",
            $host,
            ".last_heartbeat_at,0)<unixepoch()*1000-",
            $millis
        )
    };
}

/// SQL: `runners` row `$runner` has a placement `seen` on a machine `seen_on`
/// for which `$condition` holds. Binds nothing.
#[macro_export]
macro_rules! placed_where {
    ($runner:literal, $condition:expr) => {
        concat!(
            "EXISTS (SELECT 1 FROM workload_placements seen
               JOIN fleet_hosts seen_on ON seen_on.id=seen.host_id
              WHERE seen.workload_id=",
            $runner,
            ".id AND (",
            $condition,
            "))"
        )
    };
}

/// SQL: `runners` row `$runner` is placed on a silent machine: one that has not
/// been heard from for the queue timeout
/// ([`queue_timeout_millis!`](crate::queue_timeout_millis)). Binds nothing.
#[macro_export]
macro_rules! on_a_silent_machine {
    ($runner:literal) => {
        $crate::placed_where!(
            $runner,
            $crate::machine_unheard_for!("seen_on", $crate::queue_timeout_millis!())
        )
    };
}

/// SQL: `fleet_hosts` row `$host` has no live work authority, so it is given no
/// command, not even a cleanup. A paused machine is one, though it still sends
/// heartbeats. Binds nothing.
#[macro_export]
macro_rules! machine_takes_no_command {
    ($host:literal) => {
        concat!(
            "COALESCE(",
            $host,
            ".authority_expires_at,0)<=unixepoch()*1000"
        )
    };
}

/// SQL: `runners` row `$runner` is placed on a machine that can't clean up now:
/// it has not been heard from for 45 seconds, or it takes no command
/// ([`machine_takes_no_command!`](crate::machine_takes_no_command)). Removing
/// the runner frees nothing until it can. Binds nothing.
#[macro_export]
macro_rules! on_a_machine_out_of_reach {
    ($runner:literal) => {
        $crate::placed_where!(
            $runner,
            concat!(
                $crate::machine_unheard_for!("seen_on", 45_000),
                " OR ",
                $crate::machine_takes_no_command!("seen_on")
            )
        )
    };
}

/// SQL: `runners` row `$runner` is placed on a machine that is heard from but
/// takes no command, as a paused one. That can last for as long as it is paused,
/// and no clock ends it. Binds nothing.
#[macro_export]
macro_rules! on_a_machine_that_only_answers {
    ($runner:literal) => {
        $crate::placed_where!(
            $runner,
            concat!(
                "NOT ",
                $crate::machine_unheard_for!("seen_on", 45_000),
                " AND ",
                $crate::machine_takes_no_command!("seen_on")
            )
        )
    };
}

/// The event that tells the operator that GitHub has given no answer about a
/// runner for some minutes (#434).
pub const GITHUB_IS_LATE_EVENT: &str = "runner.github_unanswered";
/// The event that marks a runner whose place is no room for a run any more
/// ([`github_gives_no_answer!`](crate::github_gives_no_answer)).
pub const GITHUB_GIVES_NO_ANSWER_EVENT: &str = "runner.github_unanswered_limit";
/// The event that ends both.
pub const GITHUB_ANSWERS_AGAIN_EVENT: &str = "runner.github_answered";

/// SQL: GitHub has given no answer about `runners` row `$runner` for so long that
/// nobody can say when it will make way (#434): the reconciler has recorded
/// [`GITHUB_GIVES_NO_ANSWER_EVENT`] and no [`GITHUB_ANSWERS_AGAIN_EVENT`] since. The
/// runner may have a job, so this removes nothing and frees no capacity. Binds
/// nothing.
#[macro_export]
macro_rules! github_gives_no_answer {
    ($runner:literal) => {
        concat!(
            "EXISTS (SELECT 1 FROM ",
            $crate::github_gives_no_answer!(@marks $runner),
            ")"
        )
    };
    (@marks $runner:literal) => {
        concat!(
            "runner_events unanswered WHERE unanswered.runner_id=",
            $runner,
            ".id AND unanswered.event='runner.github_unanswered_limit'
               AND NOT EXISTS (SELECT 1 FROM runner_events answered
                 WHERE answered.runner_id=unanswered.runner_id AND answered.event='runner.github_answered'
                   AND answered.created_at>=unanswered.created_at)"
        )
    };
}

/// SQL: when `runners` row `$runner` was marked so
/// ([`github_gives_no_answer!`](crate::github_gives_no_answer)), in milliseconds: the
/// earliest mark without an answer since, and NULL for a runner that is not marked.
/// Binds nothing.
#[macro_export]
macro_rules! github_gives_no_answer_since {
    ($runner:literal) => {
        concat!(
            "(SELECT MIN(unanswered.created_at) FROM ",
            $crate::github_gives_no_answer!(@marks $runner),
            ")"
        )
    };
}

/// SQL: `runners` row `$runner` keeps a place GitHub gives no answer about (#448): it
/// is in service and idle, it is marked
/// ([`github_gives_no_answer!`](crate::github_gives_no_answer)), and its placement
/// holds capacity that is not released. What the pool's page counts and the runners
/// list marks. It only tells: the runner may have a job, so nothing is removed for it.
/// Binds nothing.
#[macro_export]
macro_rules! keeps_an_unanswered_place {
    ($runner:literal) => {
        concat!(
            "(",
            $crate::runner_in_service!($runner),
            " AND ",
            $runner,
            ".busy=0 AND ",
            $crate::github_gives_no_answer!($runner),
            " AND EXISTS (SELECT 1 FROM workload_placements placed
               JOIN capacity_allocations held ON held.placement_id=placed.id AND held.state!='released'
              WHERE placed.workload_id=",
            $runner,
            ".id))"
        )
    };
}

/// The idle runners of a pool that are marked so
/// ([`github_gives_no_answer!`](crate::github_gives_no_answer)). Binds the pool.
pub const UNANSWERED_RUNNERS: &str = concat!(
    "SELECT r.id FROM runners r WHERE r.pool_id=? AND ",
    crate::runner_in_service!("r"),
    " AND r.busy=0 AND ",
    crate::github_gives_no_answer!("r")
);

/// SQL: `runners` row `$runner` was placed in an earlier epoch of its machine,
/// which has been recovered or enrolled again since. It can't be inspected any
/// more, only cleaned up. Binds nothing.
#[macro_export]
macro_rules! of_an_earlier_epoch {
    ($runner:literal) => {
        $crate::placed_where!($runner, "seen.host_epoch<>seen_on.epoch")
    };
}

/// SQL: nobody can say whether `runners` row `$runner` will ever take a job: its
/// machine is silent ([`on_a_silent_machine!`](crate::on_a_silent_machine)), or
/// has started a new epoch
/// ([`of_an_earlier_epoch!`](crate::of_an_earlier_epoch)). Said of the runner's
/// placement by [`placement_out_of_sight!`](crate::placement_out_of_sight), as
/// for the repair of a lost one (#422). Binds nothing.
#[macro_export]
macro_rules! runner_out_of_sight {
    ($runner:literal) => {
        $crate::placed_where!($runner, $crate::placement_out_of_sight!("seen", "seen_on"))
    };
}

/// SQL: how many placements of the pool whose id is `$pool_id` may still have a
/// runner although no runner row in service stands for them: nothing has proved
/// the runner gone, or its room is still held. Admission counts them too
/// (`fleet::admission::MANAGED_RUNNER_COUNT`), and this reads them as it does:
/// from the two partial indexes of migration 0059, which hold only the few
/// placements concerned, never from the pool's history. `$which` narrows them,
/// on the placement `left_over`, its machine `gone_host` and its runner row
/// `gone` (all NULL when there is none). Binds nothing.
#[macro_export]
macro_rules! unsettled_without_row {
    ($pool_id:expr, $which:expr) => {
        concat!(
            "((SELECT COUNT(*)
                 FROM workload_placements left_over INDEXED BY workload_placements_unsettled_idx",
            $crate::unsettled_without_row!(@of $pool_id, $which),
            " AND (left_over.local_absence_proven_at IS NULL OR left_over.delayed_starts_excluded_at IS NULL))
             +(SELECT COUNT(*) FROM workload_placements left_over",
            $crate::unsettled_without_row!(@of $pool_id, $which),
            " AND left_over.id IN (SELECT held_room.placement_id
                    FROM capacity_allocations held_room INDEXED BY capacity_allocations_held_idx
                   WHERE held_room.state != 'released')
                AND left_over.local_absence_proven_at IS NOT NULL
                AND left_over.delayed_starts_excluded_at IS NOT NULL))"
        )
    };
    (@of $pool_id:expr, $which:expr) => {
        concat!(
            " CROSS JOIN workload_intents gone_intent ON gone_intent.id=left_over.intent_id
              CROSS JOIN fleet_hosts gone_host ON gone_host.id=left_over.host_id
              LEFT JOIN runners gone ON gone.id=left_over.workload_id
              WHERE gone_intent.pool_id=",
            $pool_id,
            " AND gone_intent.kind='ci_runner' AND (gone.id IS NULL OR NOT ",
            $crate::runner_in_service!("gone"),
            ") AND (",
            $which,
            ")"
        )
    };
}

/// SQL: a placement of [`unsettled_without_row!`](crate::unsettled_without_row)
/// has been unusable for the queue timeout: its machine is silent, or its
/// runner left service that long ago and the machine was not first asked to clean
/// it up since: after a long job it is asked only when the job has ended. The
/// row's own clock covers a machine that answers but can't or won't clean up. Any
/// other is on its way back, as after every job. Binds nothing.
#[macro_export]
macro_rules! stuck {
    () => {
        $crate::stuck!("")
    };
    // With ` AND …` the second half holds only where that does too.
    ($and:expr) => {
        concat!(
            "(",
            $crate::machine_unheard_for!("gone_host", $crate::queue_timeout_millis!()),
            " OR (COALESCE(gone.deleted_at,gone.updated_at,0)<=unixepoch()*1000-",
            $crate::queue_timeout_millis!(),
            " AND COALESCE((SELECT MIN(first.issued_at) FROM host_commands first
                    WHERE first.placement_id=left_over.id AND first.kind='cleanup'),0)<=unixepoch()*1000-",
            $crate::queue_timeout_millis!(),
            $and,
            "))"
        )
    };
}

/// SQL: a job holds the runner of a placement of
/// [`unsettled_without_row!`](crate::unsettled_without_row), so that `GridOps`
/// has not asked the machine to clean it up
/// ([`open_job_keeps_runner!`](crate::open_job_keeps_runner), #421). A cleanup
/// that was asked for counts whatever the job's row says: the machine reported
/// the runner gone, and the end of the job is late. Binds nothing.
#[macro_export]
macro_rules! kept_by_its_job {
    () => {
        concat!(
            "(NOT EXISTS (SELECT 1 FROM host_commands asked_for
                    WHERE asked_for.placement_id=left_over.id AND asked_for.kind='cleanup') AND ",
            $crate::open_job_keeps_runner!(one_of_many "gone"),
            ")"
        )
    };
}

/// SQL: a placement of [`unsettled_without_row!`](crate::unsettled_without_row)
/// is not on its way back soon: it is [`stuck!`](crate::stuck), or
/// [`kept_by_its_job!`](crate::kept_by_its_job). Binds nothing.
#[macro_export]
macro_rules! not_coming_back {
    () => {
        concat!(
            "(",
            $crate::stuck!(),
            " OR ",
            $crate::kept_by_its_job!(),
            ")"
        )
    };
}

/// SQL: nothing gives back the place of a placement of
/// [`unsettled_without_row!`](crate::unsettled_without_row), so nobody waits for
/// it. It is [`stuck!`](crate::stuck), and its job, which ends, doesn't hold it.
/// On a silent machine not even the end of a job gives the place back. Binds
/// nothing.
#[macro_export]
macro_rules! nothing_gives_back {
    () => {
        $crate::stuck!(concat!(" AND NOT ", $crate::kept_by_its_job!()))
    };
}

/// SQL: another plain runner of a pool has just been claimed to make room and is
/// still in service, since its removal asks GitHub first: idle, connected before
/// the grace period, and its row changed within it although no job of it ended.
/// Its place is on its way. Binds the pool, the runner that is wanted now, and
/// the end of the grace period.
pub const ANOTHER_RUNNER_IS_CLAIMED: &str = "SELECT EXISTS (SELECT 1 FROM runners claimed
      WHERE claimed.pool_id=?1 AND claimed.id!=?2 AND claimed.status IN ('online','idle')
        AND claimed.busy=0 AND claimed.deleted_at IS NULL AND claimed.target_run_id IS NULL
        AND claimed.registered_at<=?3 AND claimed.updated_at>?3
        AND NOT EXISTS (SELECT 1 FROM workflow_jobs last
                         WHERE last.id=claimed.last_job_id AND last.updated_at>?3))";

/// SQL: `runners` row `$runner`, registered for one run, is on the way for a job
/// of it: recorded, not deleted, without a job yet, and not out of sight
/// ([`runner_out_of_sight!`](crate::runner_out_of_sight)). Everything that asks
/// whether a job still needs a runner uses this, so a runner that stops counting
/// stops counting everywhere. It keeps its place in its own pool all the same.
/// Binds nothing.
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
            $crate::run_runner_has_its_job!($runner),
            " AND NOT ",
            $crate::runner_out_of_sight!($runner),
            ")"
        )
    };
}

/// SQL: `runners` row `$runner`, registered for one run, has a job of that run or
/// has had its last: such a job names it, whatever the runner's own row says. The
/// job's row is written first, and after the job the runner is shown online without
/// one until its machine has cleaned up. An ephemeral runner takes no other job after
/// it (#439). The run's index finds those jobs. Binds nothing.
#[macro_export]
macro_rules! run_runner_has_its_job {
    ($runner:literal) => {
        concat!(
            "EXISTS (SELECT 1 FROM workflow_jobs its_job WHERE its_job.run_id=",
            $runner,
            ".target_run_id AND its_job.runner_name=",
            $runner,
            ".name AND (its_job.status='in_progress' OR (its_job.status='completed' AND ",
            $runner,
            ".ephemeral=1)))"
        )
    };
}

/// SQL: run `$run` has more jobs waiting for `$label` than runners with that
/// label on the way ([`run_runner_on_the_way!`](crate::run_runner_on_the_way)),
/// over every pool and machine. Both sides count by label: a run may ask for two pools'
/// labels, and a runner carries one. Spliced into the statements that record
/// a runner, so that two passes, pools or processes never start one too many
/// between them: `SQLite` runs one write at a time. Binds nothing.
///
/// With `but_for $requests`, a JSON array, those start requests don't count while
/// they wait for a machine: they wait in other pools, for a job this one counts
/// ([`waiting_elsewhere`](crate::PoolDemand::waiting_elsewhere)).
///
/// With `placed` no runner counts that still waits for a machine: whether the run
/// has a job left for the next one that a machine takes. With `in_pool $pool` none
/// counts that waits for a machine in another pool than `$pool`.
#[macro_export]
macro_rules! run_needs_runner {
    ($run:literal, $label:literal) => {
        $crate::run_needs_runner!(@counting $run, $label, "")
    };
    ($run:literal, $label:literal, placed) => {
        $crate::run_needs_runner!(@counting $run, $label,
            " AND NOT EXISTS (SELECT 1 FROM workload_intents waits
                WHERE waits.workload_id=coming.id AND waits.status='queued')")
    };
    ($run:literal, $label:literal, in_pool $pool:literal) => {
        $crate::run_needs_runner!(@counting $run, $label, concat!(
            " AND NOT EXISTS (SELECT 1 FROM workload_intents waits
                WHERE waits.workload_id=coming.id AND waits.status='queued' AND waits.pool_id!=",
            $pool,
            ")"
        ))
    };
    ($run:literal, $label:literal, but_for $requests:literal) => {
        $crate::run_needs_runner!(@counting $run, $label, concat!(
            " AND coming.id NOT IN (SELECT elsewhere.workload_id FROM workload_intents elsewhere
                WHERE elsewhere.status='queued' AND elsewhere.id IN (SELECT value FROM json_each(",
            $requests,
            ")))"
        ))
    };
    (@counting $run:literal, $label:literal, $and:expr) => {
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
            ")",
            $and,
            "))"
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

/// Whether run `?1` needs another runner with label `?2`, not counting the start
/// requests in the JSON array `?3` that still wait for a machine
/// ([`run_needs_runner!`](crate::run_needs_runner)).
pub const RUN_NEEDS_RUNNER: &str = concat!(
    "SELECT ",
    crate::run_needs_runner!("wanted.run_id", "wanted.label", but_for "?3"),
    " FROM (SELECT ?1 AS run_id,?2 AS label) wanted"
);

/// Whether the run of runner `?1` has more jobs waiting for the runner's label than
/// runners that a machine or the built-in host has taken
/// ([`run_needs_runner!`](crate::run_needs_runner)). No row for a runner that is for
/// any job.
pub const RUN_NEEDS_A_PLACED_RUNNER: &str = concat!(
    "SELECT ",
    crate::run_needs_runner!("asking.target_run_id", "asking.target_run_label", placed),
    " FROM runners asking WHERE asking.id=?1 AND asking.target_run_id IS NOT NULL"
);

/// The other start requests that still wait for a machine for the run and label of
/// runner `?1`, in whichever pool.
pub const REQUESTS_BESIDE: &str = "SELECT request.id FROM runners placed
       JOIN runners other ON other.target_run_id=placed.target_run_id AND other.id!=placed.id
        AND lower(other.target_run_label)=lower(placed.target_run_label)
        AND other.status='starting' AND other.deleted_at IS NULL
       JOIN workload_intents request ON request.workload_id=other.id AND request.status='queued'
      WHERE placed.id=?1";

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
/// a job waiting for its label after that. One of an earlier epoch of its
/// machine is not kept, since it covers no run. One on a silent machine is left
/// out: removing it frees nothing, and its row is what tells it apart when the
/// machine comes back.
pub const SETTLED_RUN_RUNNERS: &str = concat!(
    "SELECT runner.id,(NOT ",
    crate::of_an_earlier_epoch!("runner"),
    " AND (COALESCE(runner.registered_at,runner.updated_at)>?3 OR ",
    run_wants_runner!("?3"),
    ")) AS wanted FROM runners runner
      WHERE runner.pool_id=?1 AND runner.target_run_id IS NOT NULL AND NOT ",
    crate::on_a_silent_machine!("runner"),
    " AND ",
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
/// and connected by `?2`, and whose place comes free once they are removed: not
/// those on a machine out of reach
/// ([`on_a_machine_out_of_reach!`](crate::on_a_machine_out_of_reach)). Each with
/// when it was first seen running.
pub const SETTLED_RUNNERS: &str = concat!(
    "SELECT runner.id,COALESCE(runner.registered_at,runner.updated_at) FROM runners runner
      WHERE runner.id IN (SELECT value FROM json_each(?1)) AND NOT ",
    crate::on_a_machine_out_of_reach!("runner"),
    " AND ",
    crate::runner_is_settled_idle!("runner", "?2")
);

/// Claims the plain fleet runner `?1` at `?3`, so that a run can have its place,
/// if it is still one of [`SETTLED_RUNNERS`] and nothing changed its row since
/// `?2`. GitHub was asked about it meanwhile (#405): a job that names it by now
/// keeps it, and of two passes that chose it one gets it.
pub const CLAIM_SETTLED_RUNNER: &str = concat!(
    "UPDATE runners AS runner SET updated_at=?3 WHERE runner.id=?1 AND runner.updated_at<=?2 AND NOT ",
    crate::on_a_machine_out_of_reach!("runner"),
    " AND ",
    crate::runner_is_settled_idle!("runner", "?2")
);

/// Whether run `run_id` has more jobs waiting for `label` than runners with it
/// on the way, but for the start requests `elsewhere` (a JSON array) that still
/// wait for a machine. The statement that records the runner asks again.
///
/// # Errors
/// The read failed.
pub async fn run_needs_runner(
    database: &SqlitePool,
    run_id: i64,
    label: &str,
    elsewhere: &str,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(RUN_NEEDS_RUNNER)
        .bind(run_id)
        .bind(label)
        .bind(elsewhere)
        .fetch_one(database)
        .await
}
