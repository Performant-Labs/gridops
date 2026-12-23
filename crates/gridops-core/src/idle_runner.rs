//! When a runner is idle for certain (#405): removing it kills no job and
//! interrupts no start. And which idle runners stay for a queued job while a run
//! waits for their place (#409).

use std::collections::{BTreeMap, HashSet};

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

/// Each idle plain GitHub runner of a pool with each queued job it could take
/// ([`queued_jobs_runner_could_take!`](crate::queued_jobs_runner_could_take)):
/// the runner; whether it can be the one that stays for a job; the job; whether
/// the job is newly queued ([`job_newly_queued!`](crate::job_newly_queued)).
///
/// One that stays for a job must be able to take it, so it is idle for certain,
/// its row has not changed in the grace period (that of a runner just claimed for
/// its removal has), it is not out of sight, and GitHub does not show it busy or
/// offline. Binds, in this order: the end of the grace period twice, a JSON array
/// of the runners GitHub does not show listening, the end of the grace period,
/// the binds of `queued_jobs_runner_could_take!`, and the pool.
pub const JOBS_OF_IDLE_RUNNERS: &str = concat!(
    "SELECT r.id,(",
    crate::runner_is_settled_idle!("r", "?"),
    " AND r.updated_at<=? AND NOT ",
    crate::runner_out_of_sight!("r"),
    " AND r.id NOT IN (SELECT value FROM json_each(?))),wj.id,",
    crate::job_newly_queued!("wj", "?"),
    " FROM runners r CROSS JOIN ",
    crate::queued_jobs_runner_could_take!(),
    " AND r.pool_id=? AND r.status IN ('online','idle') AND r.busy=0 AND r.deleted_at IS NULL
      AND r.ci_platform='github' AND r.target_run_id IS NULL"
);

/// The idle plain runners of pool `pool_id` that may not make room for a run
/// because of a queued plain job (#405, #409): GitHub may have given it to any
/// runner that could take it, and not say so yet.
///
/// - For a job's first moments in the queue, until `settled_before` is past
///   them, every runner that could take it stays.
/// - After that one runner stays for each job: a runner may go when the others
///   can still take as many of the waiting jobs, each its own, as with it.
///
/// `not_listening` are the runners GitHub does not show listening for jobs.
///
/// # Errors
/// The read failed.
pub async fn runners_jobs_need<'e, E>(
    executor: E,
    pool_id: &str,
    settled_before: i64,
    not_listening: &[String],
) -> Result<HashSet<String>, sqlx::Error>
where
    E: sqlx::SqliteExecutor<'e>,
{
    let (cutoff, now) = crate::platform_eligibility();
    let rows: Vec<(String, bool, i64, bool)> = sqlx::query_as(JOBS_OF_IDLE_RUNNERS)
        .bind(settled_before)
        .bind(settled_before)
        .bind(serde_json::to_string(not_listening).unwrap_or_else(|_| "[]".into()))
        .bind(settled_before)
        .bind(crate::runner_arch_label())
        .bind(cutoff)
        .bind(now)
        .bind(pool_id)
        .fetch_all(executor)
        .await?;
    let mut runners = BTreeMap::<String, IdleRunner>::new();
    for (id, can_stay, job, new) in rows {
        let runner = runners.entry(id).or_default();
        runner.can_stay = can_stay;
        runner.has_new_job |= new;
        runner.jobs.push(job);
    }
    Ok(runners
        .iter()
        .filter(|(id, runner)| {
            runner.has_new_job || {
                let others = runners
                    .iter()
                    .filter(|(other, runner)| other != id && runner.can_stay)
                    .map(|(_, runner)| runner.jobs.as_slice())
                    .collect::<Vec<_>>();
                let without = jobs_taken(&others);
                jobs_taken(&[others.as_slice(), &[runner.jobs.as_slice()]].concat()) > without
            }
        })
        .map(|(id, _)| id.clone())
        .collect())
}

/// An idle runner and the queued jobs it could take.
#[derive(Default)]
struct IdleRunner {
    can_stay: bool,
    has_new_job: bool,
    jobs: Vec<i64>,
}

/// How many jobs the runners can take at once, one each: the size of the largest
/// matching. `runners` holds the jobs each could take. A runner whose jobs are
/// all taken gets one if a runner before it can move on to another.
fn jobs_taken(runners: &[&[i64]]) -> usize {
    fn place(
        runner: usize,
        runners: &[&[i64]],
        taken: &mut BTreeMap<i64, usize>,
        tried: &mut HashSet<i64>,
    ) -> bool {
        runners[runner].iter().any(|job| {
            tried.insert(*job)
                && match taken.get(job).copied() {
                    Some(other) if !place(other, runners, taken, tried) => false,
                    _ => {
                        taken.insert(*job, runner);
                        true
                    }
                }
        })
    }
    let mut taken = BTreeMap::new();
    (0..runners.len())
        .filter(|runner| place(*runner, runners, &mut taken, &mut HashSet::new()))
        .count()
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A job is newly queued without a time, and with one that is not over, or
    /// still to come. The column can't be null today; the rule doesn't rest on
    /// that.
    #[tokio::test]
    async fn a_queue_time_that_is_missing_or_still_to_come_is_new() -> anyhow::Result<()> {
        let database = sqlx::SqlitePool::connect("sqlite::memory:").await?;
        for (at, new) in [
            (None, true),
            (Some(0), true),
            (Some(1), false),
            (Some(1_000), false),
            (Some(1_001), true),
            (Some(i64::MAX), true),
        ] {
            let found: bool = sqlx::query_scalar(concat!(
                "SELECT ",
                crate::job_newly_queued!("wj", "1000"),
                " FROM (SELECT ? AS updated_at) wj"
            ))
            .bind(at)
            .fetch_one(&database)
            .await?;
            assert_eq!(found, new, "{at:?}");
        }
        Ok(())
    }

    /// The largest matching, also where the first choice has to move on, and
    /// with jobs nobody or several could take.
    #[test]
    fn each_runner_takes_one_job_of_those_it_could_take() {
        for (runners, expected) in [
            (&[][..], 0),
            (&[&[][..]][..], 0),
            (&[&[1][..], &[1]], 1),
            (&[&[1, 2][..], &[1]], 2),
            (&[&[1, 2][..], &[2, 3], &[1]], 3),
            (&[&[1, 2][..], &[1, 2], &[1, 2]], 2),
        ] {
            assert_eq!(jobs_taken(runners), expected, "{runners:?}");
        }
    }
}
