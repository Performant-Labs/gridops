//! When a runner is idle for certain (#405): removing it kills no job and
//! interrupts no start. And which idle runners stay for a queued job while a run
//! waits for their place (#409).

use std::collections::{BTreeMap, BTreeSet, HashSet};

use sqlx::SqliteConnection;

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
///   A statement about many plain runners (`one_of_many`) reads the open jobs
///   once for all of them
///   ([`open_jobs_name_runner!`](crate::open_jobs_name_runner)).
///
/// What none of these can show is a job GitHub gave the runner that `GridOps`
/// has not heard of. GitHub then refuses to remove the runner, and it is kept.
/// `$before` is a bind or an expression.
#[macro_export]
macro_rules! runner_is_settled_idle {
    ($runner:literal, $before:literal) => {
        $crate::runner_is_settled_idle!(
            @unless $crate::open_job_names_runner!(
                " INDEXED BY workflow_jobs_open_created_idx",
                "",
                $runner
            ),
            $runner,
            $before
        )
    };
    (for_a_run $runner:literal, $before:literal) => {
        $crate::runner_is_settled_idle!(
            @unless $crate::open_job_names_runner!(
                "",
                concat!("taken.run_id=", $runner, ".target_run_id AND "),
                $runner
            ),
            $runner,
            $before
        )
    };
    (one_of_many $runner:literal, $before:literal) => {
        $crate::runner_is_settled_idle!(
            @unless $crate::open_jobs_name_runner!($runner),
            $runner,
            $before
        )
    };
    (@unless $named:expr, $runner:literal, $before:literal) => {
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
            $named,
            ")"
        )
    };
}

/// The idle plain GitHub runners of a pool, or the one with an id: where each is
/// registered, its provider, system and architecture as its row or platform has
/// them, whether it is a machine's, and whether it can be the one that stays for
/// a job, as far as the database knows. One that stays must be able to take the
/// job, so it is idle for certain, its row has not changed in the grace period
/// (that of a runner just claimed for its removal has) and it is not out of
/// sight. Each runner is looked at once, and the open jobs once for all of them.
///
/// Binds the end of the grace period twice, the pool, and the runner or NULL.
pub const IDLE_PLAIN_RUNNERS: &str = concat!(
    "SELECT r.id,r.target_repository_id,lower(r.provider),lower(r.os),
            lower(COALESCE((SELECT profile.architecture FROM workload_intents mine
                              JOIN pool_execution_profiles profile ON profile.id=mine.profile_id
                             WHERE mine.workload_id=r.id),r.architecture)),
            EXISTS (SELECT 1 FROM workload_intents own WHERE own.workload_id=r.id),(",
    crate::runner_is_settled_idle!(one_of_many "r", "?"),
    " AND r.updated_at<=? AND NOT ",
    crate::runner_out_of_sight!("r"),
    ") FROM runners r
      WHERE r.pool_id=? AND r.id=COALESCE(?,r.id) AND r.status IN ('online','idle')
        AND r.busy=0 AND r.deleted_at IS NULL AND r.ci_platform='github' AND r.target_run_id IS NULL"
);

/// The queued jobs a plain runner of a pool may be given, those that are alike
/// counted together: their repository, whether it is one of the pool's
/// installation, their labels, whether one is newly queued
/// ([`job_newly_queued!`](crate::job_newly_queued)), and how many there are. The
/// open jobs are read once, whatever the number of runners. Binds the pool, then
/// the end of the grace period.
pub const WAITING_PLAIN_JOBS: &str = concat!(
    "SELECT repo.id,COALESCE(repo.installation_id=(SELECT pool.installation_id FROM runner_pools pool WHERE pool.id=?),0),
            wj.labels,MAX(",
    crate::job_newly_queued!("wj", "?"),
    "),COUNT(*) FROM ",
    crate::queued_plain_jobs!(),
    " GROUP BY repo.id,wj.labels"
);

/// Which of the systems in a JSON array of `[os, architecture]` run which of the
/// label sets in a JSON array, by their places in the arrays, in one pool
/// ([`runner_takes_the_labels!`](crate::runner_takes_the_labels), so each set is
/// matched once per system). Binds the pool, the systems, the label sets, then what
/// `runner_takes_the_labels!` does.
pub const LABELS_SYSTEMS_RUN: &str = concat!(
    "SELECT r.at,wj.at FROM
        (SELECT system.key AS at,json_extract(system.value,'$[0]') AS os,
                json_extract(system.value,'$[1]') AS architecture,? AS pool_id
           FROM json_each(?) system) r
      CROSS JOIN (SELECT asked.key AS at,asked.value AS labels,NULL AS run_id FROM json_each(?) asked) wj
      WHERE ",
    crate::runner_takes_the_labels!("r.architecture")
);

/// What GitHub last showed of the runners on machines.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LastShown {
    /// Online and without a job.
    pub listening: HashSet<String>,
    pub offline: HashSet<String>,
}

/// The idle plain runners of a pool that queued plain jobs keep from making room
/// for a run.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct NeededRunners {
    /// A newly queued job could be with any of them.
    pub by_new_jobs: BTreeSet<String>,
    /// The others can't take as many of the older jobs without it.
    pub by_older_jobs: BTreeSet<String>,
    /// Every idle plain runner that could take a queued plain job, needed or not:
    /// while no run waits, all of these stay (#405).
    pub could_take_a_job: BTreeSet<String>,
}

impl NeededRunners {
    #[must_use]
    pub fn contains(&self, runner: &str) -> bool {
        self.by_new_jobs.contains(runner) || self.by_older_jobs.contains(runner)
    }

    pub fn iter(&self) -> impl Iterator<Item = &String> {
        self.by_new_jobs.iter().chain(&self.by_older_jobs)
    }
}

/// The idle plain runners of pool `pool_id` that may not make room for a run
/// because of a queued plain job (#405, #409): GitHub may have given it to any
/// runner that could take it, and not say so yet.
///
/// - For a job's first moments in the queue, until `settled_before` is past
///   them, every runner that could take it stays.
/// - After that one runner stays for each job: a runner may go when the others
///   can still take as many of the waiting jobs, each its own, as with it. A
///   machine's runner counts among those others only if GitHub last showed it
///   listening, and none that GitHub shows offline stays for such a job.
///
/// Reads the open jobs once and each runner once; a set of labels is matched once
/// per system the runners run on.
///
/// # Errors
/// A read failed.
pub async fn runners_jobs_need(
    connection: &mut SqliteConnection,
    pool_id: &str,
    settled_before: i64,
    shown: &LastShown,
) -> Result<NeededRunners, sqlx::Error> {
    let jobs = waiting_jobs(connection, pool_id, settled_before).await?;
    let runners = idle_runners(connection, pool_id, settled_before, shown, None).await?;
    let takes = jobs_taken_by(connection, pool_id, &jobs, &runners).await?;
    let mut needed = NeededRunners::default();
    // Runners that take the same jobs are needed or not alike.
    let mut answers = BTreeMap::new();
    for runner in &runners {
        let kinds = &takes[&runner.class];
        if !kinds.is_empty() {
            needed.could_take_a_job.insert(runner.id.clone());
        }
        if kinds.iter().any(|kind| jobs[*kind].new) {
            needed.by_new_jobs.insert(runner.id.clone());
        } else if !shown.offline.contains(&runner.id)
            && *answers
                .entry((&runner.class, runner.can_stay))
                .or_insert_with(|| older_jobs_need(runner, &runners, &takes, &jobs))
        {
            needed.by_older_jobs.insert(runner.id.clone());
        }
    }
    Ok(needed)
}

/// Whether queued plain jobs keep `runner` alone, by the rule of
/// [`runners_jobs_need`]. For a claim, which reads it under the write lock: the
/// runner's own jobs come first, and the pool's other runners only if it has any.
///
/// # Errors
/// A read failed.
pub async fn jobs_need_runner(
    connection: &mut SqliteConnection,
    pool_id: &str,
    runner: &str,
    settled_before: i64,
    shown: &LastShown,
) -> Result<bool, sqlx::Error> {
    let jobs = waiting_jobs(connection, pool_id, settled_before).await?;
    if jobs.is_empty() {
        return Ok(false);
    }
    let own = idle_runners(connection, pool_id, settled_before, shown, Some(runner)).await?;
    let Some(chosen) = own.first() else {
        return Ok(false);
    };
    let takes = jobs_taken_by(connection, pool_id, &jobs, &own).await?;
    let kinds = &takes[&chosen.class];
    if kinds.is_empty() || kinds.iter().any(|kind| jobs[*kind].new) {
        return Ok(!kinds.is_empty());
    }
    if shown.offline.contains(runner) {
        return Ok(false);
    }
    let runners = idle_runners(connection, pool_id, settled_before, shown, None).await?;
    let takes = jobs_taken_by(connection, pool_id, &jobs, &runners).await?;
    Ok(older_jobs_need(chosen, &runners, &takes, &jobs))
}

/// Queued jobs that are alike: any runner takes all of them or none.
struct WaitingJobs {
    repository: i64,
    /// The repository is of the pool's installation.
    of_the_pools_installation: bool,
    labels: String,
    /// One of them is newly queued.
    new: bool,
    count: usize,
}

/// What decides which jobs a runner takes.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct Class {
    /// Where it is registered; `None` for the whole organization.
    repository: Option<i64>,
    os: String,
    architecture: String,
}

struct IdleRunner {
    id: String,
    class: Class,
    /// It can be the one that stays for a job.
    can_stay: bool,
}

async fn waiting_jobs(
    connection: &mut SqliteConnection,
    pool_id: &str,
    settled_before: i64,
) -> Result<Vec<WaitingJobs>, sqlx::Error> {
    Ok(
        sqlx::query_as::<_, (i64, bool, String, bool, i64)>(WAITING_PLAIN_JOBS)
            .bind(pool_id)
            .bind(settled_before)
            .fetch_all(connection)
            .await?
            .into_iter()
            .map(
                |(repository, of_the_pools_installation, labels, new, count)| WaitingJobs {
                    repository,
                    of_the_pools_installation,
                    labels,
                    new,
                    count: usize::try_from(count).unwrap_or_default(),
                },
            )
            .collect(),
    )
}

/// The pool's idle plain runners, or only the one called `only`.
///
/// The system of a built-in runner is that of the built-in host, as for the jobs
/// the pool is given ([`pool_platforms!`](crate::pool_platforms)): Docker runs
/// Linux on the server's architecture and Tart macOS on arm64. The row doesn't
/// say so for a runner started from the web app.
async fn idle_runners(
    connection: &mut SqliteConnection,
    pool_id: &str,
    settled_before: i64,
    shown: &LastShown,
    only: Option<&str>,
) -> Result<Vec<IdleRunner>, sqlx::Error> {
    type Row = (String, Option<i64>, String, String, String, bool, bool);
    let rows: Vec<Row> = sqlx::query_as(IDLE_PLAIN_RUNNERS)
        .bind(settled_before)
        .bind(settled_before)
        .bind(pool_id)
        .bind(only)
        .fetch_all(connection)
        .await?;
    Ok(rows
        .into_iter()
        .map(
            |(id, repository, provider, os, architecture, on_a_machine, can_stay)| {
                let (os, architecture) = if on_a_machine {
                    (os, architecture)
                } else if provider == "tart" {
                    ("macos".to_owned(), "arm64".to_owned())
                } else {
                    (
                        "linux".to_owned(),
                        crate::runner_arch_label().to_ascii_lowercase(),
                    )
                };
                IdleRunner {
                    can_stay: can_stay && (!on_a_machine || shown.listening.contains(&id)),
                    id,
                    class: Class {
                        repository,
                        os,
                        architecture,
                    },
                }
            },
        )
        .collect())
}

/// Which of `jobs` each class of `runners` takes, by their places.
async fn jobs_taken_by(
    connection: &mut SqliteConnection,
    pool_id: &str,
    jobs: &[WaitingJobs],
    runners: &[IdleRunner],
) -> Result<BTreeMap<Class, Vec<usize>>, sqlx::Error> {
    let classes = runners
        .iter()
        .map(|runner| runner.class.clone())
        .collect::<BTreeSet<_>>();
    let systems = classes
        .iter()
        .map(|class| (class.os.as_str(), class.architecture.as_str()))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let labels = jobs
        .iter()
        .map(|jobs| jobs.labels.as_str())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    if systems.is_empty() || labels.is_empty() {
        return Ok(classes
            .into_iter()
            .map(|class| (class, Vec::new()))
            .collect());
    }
    let (cutoff, now) = crate::platform_eligibility();
    let runs: Vec<(i64, i64)> = sqlx::query_as(LABELS_SYSTEMS_RUN)
        .bind(pool_id)
        .bind(json(&systems))
        .bind(json(&labels))
        .bind(crate::runner_arch_label())
        .bind(cutoff)
        .bind(now)
        .fetch_all(connection)
        .await?;
    let runs = runs
        .into_iter()
        .filter_map(|(system, set)| {
            Some((
                *systems.get(usize::try_from(system).ok()?)?,
                *labels.get(usize::try_from(set).ok()?)?,
            ))
        })
        .collect::<HashSet<_>>();
    Ok(classes
        .iter()
        .map(|class| {
            let system = (class.os.as_str(), class.architecture.as_str());
            let takes = |jobs: &WaitingJobs| {
                class
                    .repository
                    .map_or(jobs.of_the_pools_installation, |repository| {
                        repository == jobs.repository
                    })
                    && runs.contains(&(system, jobs.labels.as_str()))
            };
            let kinds = (0..jobs.len()).filter(|at| takes(&jobs[*at])).collect();
            (class.clone(), kinds)
        })
        .collect())
}

fn json(value: &impl serde::Serialize) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "[]".to_owned())
}

/// Whether the runners that can stay take fewer of the jobs without `runner` than
/// with it.
fn older_jobs_need(
    runner: &IdleRunner,
    runners: &[IdleRunner],
    takes: &BTreeMap<Class, Vec<usize>>,
    jobs: &[WaitingJobs],
) -> bool {
    let counts = jobs.iter().map(|jobs| jobs.count).collect::<Vec<_>>();
    let mut others = BTreeMap::<&Class, usize>::new();
    for other in runners {
        if other.can_stay && other.id != runner.id {
            *others.entry(&other.class).or_default() += 1;
        }
    }
    let most = |standing: &BTreeMap<&Class, usize>| {
        let standing = standing
            .iter()
            .map(|(class, count)| (*count, takes.get(*class).map_or(&[][..], Vec::as_slice)))
            .collect::<Vec<_>>();
        jobs_taken(&standing, &counts)
    };
    let without = most(&others);
    *others.entry(&runner.class).or_default() += 1;
    most(&others) > without
}

/// How many jobs the runners can take at once, one each: the size of the largest
/// matching. `runners` has, for each group of runners that take the same jobs,
/// their number and the kinds of jobs they take; `jobs` how many there are of each
/// kind. A runner whose jobs are all taken gets one if a runner before it can
/// move on to another.
fn jobs_taken(runners: &[(usize, &[usize])], jobs: &[usize]) -> usize {
    struct Taken<'a> {
        runners: &'a [(usize, &'a [usize])],
        /// Per kind: the jobs left, and how many each group has taken.
        left: Vec<usize>,
        by: Vec<BTreeMap<usize, usize>>,
    }
    impl Taken<'_> {
        /// Finds a job for one more runner of `group`.
        fn place(&mut self, group: usize, tried: &mut [bool]) -> bool {
            for &kind in self.runners[group].1 {
                if std::mem::replace(&mut tried[kind], true) {
                    continue;
                }
                let free = if self.left[kind] > 0 {
                    self.left[kind] -= 1;
                    true
                } else {
                    let holders = self.by[kind].keys().copied().collect::<Vec<_>>();
                    match holders
                        .into_iter()
                        .find(|holder| *holder != group && self.place(*holder, tried))
                    {
                        Some(holder) => {
                            if let Some(count) = self.by[kind].get_mut(&holder) {
                                *count -= 1;
                                if *count == 0 {
                                    self.by[kind].remove(&holder);
                                }
                            }
                            true
                        }
                        None => false,
                    }
                };
                if free {
                    *self.by[kind].entry(group).or_default() += 1;
                    return true;
                }
            }
            false
        }
    }
    let mut taken = Taken {
        runners,
        left: jobs.to_vec(),
        by: vec![BTreeMap::new(); jobs.len()],
    };
    runners
        .iter()
        .enumerate()
        .map(|(group, (count, _))| {
            // Once one of a group finds nothing, neither does the next.
            (0..*count)
                .take_while(|_| taken.place(group, &mut vec![false; jobs.len()]))
                .count()
        })
        .sum()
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
            let one_each = runners.iter().map(|jobs| (1, *jobs)).collect::<Vec<_>>();
            assert_eq!(jobs_taken(&one_each, &[1; 4]), expected, "{runners:?}");
        }
    }

    /// Runners and jobs that are alike are counted together. That gives what
    /// trying every way to hand out the jobs gives, one runner and job at a time:
    /// here for three groups of up to two runners and three kinds of up to two
    /// jobs, whatever each group takes.
    #[test]
    fn groups_of_runners_and_jobs_take_as_many_as_one_by_one() {
        fn one_by_one(runners: &[&[usize]], left: &mut [usize]) -> usize {
            let Some((runner, others)) = runners.split_first() else {
                return 0;
            };
            let mut most = one_by_one(others, left);
            for kind in *runner {
                if left[*kind] > 0 {
                    left[*kind] -= 1;
                    most = most.max(1 + one_by_one(others, left));
                    left[*kind] += 1;
                }
            }
            most
        }
        const SETS: [&[usize]; 8] = [&[], &[0], &[1], &[2], &[0, 1], &[1, 2], &[2, 0], &[0, 1, 2]];
        for case in 0..8 * 8 * 8 * 27 {
            let sets = [case % 8, case / 8 % 8, case / 64 % 8].map(|set| SETS[set]);
            let jobs = [case / 512 % 3, case / 1536 % 3, case / 4608 % 3];
            let groups = [(1, sets[0]), (2, sets[1]), (2, sets[2])];
            let singles = groups
                .iter()
                .flat_map(|(count, set)| std::iter::repeat_n(*set, *count))
                .collect::<Vec<_>>();
            assert_eq!(
                jobs_taken(&groups, &jobs),
                one_by_one(&singles, &mut jobs.clone()),
                "{groups:?} and {jobs:?}"
            );
        }
    }
}
