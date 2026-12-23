//! A run waits, and so does a plain job that idle runners could take (#405,
//! #409). GitHub may have given the job to any of them already, and show it as
//! queued still. So for the job's first two minutes in the queue every one of
//! them stays; after that one stays for each such job, and the others may make
//! room for the run. The two minutes count from when `GridOps` learned that the
//! job is queued, not from GitHub's own times.
//!
//! The same in a full pool, where the run has no place, and on a full machine,
//! where its start request waits. Whole reconciler passes on the real database
//! file, on the fleet machine of the parent module. GitHub shows every runner
//! idle for longer than the grace period, unless a test says otherwise.

use std::collections::BTreeSet;

use gridops_core::fleet::PlacementId;

use super::blocked_starts::{number, removed, warm_fleet};
use super::silent_machines::another_run;
use super::*;

/// What is full, so that a run waits.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Full {
    Pool,
    Machine,
}

pub(super) const BOTH: [Full; 2] = [Full::Pool, Full::Machine];

/// `pool-gh` with `count` warm runners, oldest first, which fill the pool or its
/// machine.
pub(super) async fn full(what: Full, count: usize) -> Result<(Fleet, Vec<String>)> {
    let wanted = i64::try_from(count)?;
    let max = if what == Full::Pool { wanted } else { 15 };
    let (fleet, runners) = warm_fleet(wanted, max, count).await?;
    let database = &fleet.setup.app.database;
    switch(database, true).await?;
    if what == Full::Machine {
        sql(
            database,
            &format!(
                "UPDATE host_resource_domains SET cpu_millis={}",
                count * 1000
            ),
        )
        .await?;
    }
    later(database, 5).await?;
    Ok((fleet, runners))
}

/// A plain job of repository 10 that has been queued for `minutes`, in its own
/// run (ten times smaller than the job's id).
pub(super) async fn plain_job(
    database: &SqlitePool,
    id: i64,
    minutes: i64,
    label: &str,
) -> Result<()> {
    sql(
        database,
        &format!(
            "{}{}",
            run(id / 10, "pull_request", "topic"),
            job(id, id / 10, minutes, label)
        ),
    )
    .await
}

/// Which of `runners` are still there, by index.
pub(super) async fn left(database: &SqlitePool, runners: &[String]) -> Result<Vec<usize>> {
    let mut left = Vec::new();
    for (index, runner) in runners.iter().enumerate() {
        if !removed(database, runner).await? {
            left.push(index);
        }
    }
    Ok(left)
}

/// Passes, two minutes apart for GitHub's word, until every runner that may go
/// has gone. The machine proves each gone at once, so that its place comes free.
async fn until_all_went(fleet: &Fleet, runners: &[String]) -> Result<Vec<usize>> {
    let database = &fleet.setup.app.database;
    let mut proven = BTreeSet::new();
    for _ in 0..=runners.len() {
        fleet.pass().await?;
        for runner in runners {
            if removed(database, runner).await? && proven.insert(runner.clone()) {
                // The pass that asks the machine to clean up.
                fleet.pass().await?;
                let placement: String =
                    sqlx::query_scalar("SELECT id FROM workload_placements WHERE workload_id=?")
                        .bind(runner)
                        .fetch_one(database)
                        .await?;
                fleet.cleaned(placement.parse::<PlacementId>()?).await?;
            }
        }
        the_clock_moves(2).await;
    }
    left(database, runners).await
}

/// A job handed out just now: GitHub shows every runner idle and the job queued,
/// though one of them has accepted it. None goes for the run.
#[tokio::test]
async fn a_job_queued_a_moment_ago_keeps_every_runner_that_could_take_it_from_a_run() -> Result<()>
{
    let mut wrong = Vec::new();
    for what in BOTH {
        let (fleet, runners) = full(what, 2).await?;
        let database = &fleet.setup.app.database;
        seen_listening(&fleet.setup).await?;
        plain_job(database, 2000, 0, LABEL).await?;
        another_run(database, 100, 1).await?;
        let stay = until_all_went(&fleet, &runners).await?;
        if stay != [0, 1] {
            wrong.push(format!("full {what:?}: only {stay:?} stay"));
        }
        fleet.finish().await?;
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    Ok(())
}

/// The same job, queued for longer than two minutes: one runner makes room for
/// the run, and the other stays for the job, however many runs wait.
#[tokio::test]
async fn a_job_queued_for_longer_keeps_one_runner_and_the_others_make_room() -> Result<()> {
    let mut wrong = Vec::new();
    for what in BOTH {
        let (fleet, runners) = full(what, 3).await?;
        let database = &fleet.setup.app.database;
        seen_listening(&fleet.setup).await?;
        plain_job(database, 2000, 3, LABEL).await?;
        for run in [100, 101, 102, 103] {
            another_run(database, run, 1).await?;
        }
        fleet.pass().await?;
        let after_one = left(database, &runners).await?.len();
        let stay = until_all_went(&fleet, &runners).await?.len();
        if (after_one, stay) != (2, 1) {
            wrong.push(format!(
                "full {what:?}: {after_one} of 3 stay after one pass and {stay} in the end"
            ));
        }
        fleet.finish().await?;
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    Ok(())
}

/// A waiting plain job of a case: its repository, the minutes it has been
/// queued, and its labels (joined as in JSON).
type Waiting = (i64, i64, &'static str);

/// What it shows, where each runner is registered, the jobs, and the runners
/// that may be left, by index.
type Case<'a> = (&'a str, &'a [Option<i64>], &'a [Waiting], &'a [&'a [usize]]);

/// Several plain jobs wait, new and old, which only some of the runners could
/// take: a runner registered in a repository takes that repository's jobs, one
/// of the organization any, and none here takes a job for `arm64` or for a label
/// the pool doesn't have. Exactly the runners the jobs need stay, whatever order
/// they are looked at in.
#[tokio::test]
async fn exactly_the_runners_that_waiting_jobs_need_stay() -> Result<()> {
    const ORG: Option<i64> = None;
    const APP: Option<i64> = Some(10);
    const WEB: Option<i64> = Some(11);
    let cases: [Case<'_>; 6] = [
        (
            "an old job in each repository",
            &[APP, WEB, WEB],
            &[(10, 3, LABEL), (11, 5, "shared")],
            &[&[0, 1], &[0, 2]],
        ),
        (
            "an old job in one repository, a new one in the other",
            &[APP, APP, WEB, WEB],
            &[(10, 3, LABEL), (11, 0, "shared")],
            &[&[0, 2, 3], &[1, 2, 3]],
        ),
        (
            "two old jobs, one for either runner of its own",
            &[ORG, APP, WEB],
            &[(10, 3, LABEL), (11, 3, LABEL)],
            &[&[0, 1], &[0, 2], &[1, 2]],
        ),
        (
            "two old jobs of one repository, which the other's runner can't take",
            &[APP, WEB, ORG],
            &[(10, 3, LABEL), (10, 4, "shared")],
            &[&[0, 2]],
        ),
        (
            "new jobs that none of them could take",
            &[APP, WEB],
            &[
                (10, 0, "self-hosted\",\"linux\",\"arm64"),
                (11, 0, "gpu"),
                (10, 3, "shared"),
            ],
            &[&[0]],
        ),
        (
            "a new job only one could take, and an old one that needs another",
            &[APP, ORG, WEB],
            &[(10, 0, LABEL), (11, 3, LABEL)],
            &[&[0, 1]],
        ),
    ];
    let mut wrong = Vec::new();
    for (case, registered, jobs, expected) in cases {
        for what in BOTH {
            let (fleet, runners) = full(what, registered.len()).await?;
            let database = &fleet.setup.app.database;
            for (runner, repository) in runners.iter().zip(registered) {
                sqlx::query("UPDATE runners SET target_repository_id=? WHERE id=?")
                    .bind(repository)
                    .bind(runner)
                    .execute(database)
                    .await?;
            }
            seen_listening(&fleet.setup).await?;
            for ((repository, minutes, labels), id) in jobs.iter().zip((2000..).step_by(10)) {
                plain_job(database, id, *minutes, labels).await?;
                sql(
                    database,
                    &format!(
                        "UPDATE workflow_runs SET repository_id={repository} WHERE id={}",
                        id / 10
                    ),
                )
                .await?;
            }
            for run in 100..=104 {
                another_run(database, run, 1).await?;
            }
            let stay = until_all_went(&fleet, &runners).await?;
            if !expected.contains(&stay.as_slice()) {
                wrong.push(format!(
                    "{case}, full {what:?}: {stay:?} stay, not one of {expected:?}"
                ));
            }
            fleet.finish().await?;
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    Ok(())
}

/// Without a time the job entered the queue, or with one that is still to come
/// (a clock was set back), nobody can say that it has waited: it counts as new.
/// (The column can't be null.)
#[tokio::test]
async fn a_job_without_a_sound_queue_time_counts_as_new() -> Result<()> {
    let mut wrong = Vec::new();
    for what in BOTH {
        for (when, at) in [
            ("missing", 0),
            ("in the future", now_millis() + 60 * MINUTE),
        ] {
            let (fleet, runners) = full(what, 2).await?;
            let database = &fleet.setup.app.database;
            seen_listening(&fleet.setup).await?;
            plain_job(database, 2000, 5, LABEL).await?;
            sql(
                database,
                &format!("UPDATE workflow_jobs SET created_at={at},updated_at={at} WHERE id=2000"),
            )
            .await?;
            another_run(database, 100, 1).await?;
            let stay = until_all_went(&fleet, &runners).await?;
            if stay != [0, 1] {
                wrong.push(format!(
                    "its time is {when}, full {what:?}: only {stay:?} stay"
                ));
            }
            fleet.finish().await?;
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    Ok(())
}

/// GitHub's list of runs and jobs as the periodic sync reads it: run 200 of
/// repository 10 with plain job 2000, `status`, which started waiting ten
/// minutes ago by GitHub's clock. Then the sync reads it.
async fn synced(setup: &Setup, status: &str) -> Result<()> {
    let ten_minutes_ago = chrono::DateTime::from_timestamp_millis(now_millis() - 10 * MINUTE)
        .context("a time")?
        .to_rfc3339();
    let run = json!({
        "id": 200, "workflow_id": 3, "name": "CI", "display_title": null, "run_number": 1,
        "run_attempt": 1, "event": "pull_request", "status": "in_progress", "conclusion": null,
        "head_branch": "topic", "head_sha": "abc", "actor": null,
        "html_url": "https://github.com/octo-org/app/actions/runs/200",
        "run_started_at": ten_minutes_ago, "created_at": ten_minutes_ago, "updated_at": ten_minutes_ago,
    });
    let job = json!({
        "id": 2000, "run_id": 200, "run_attempt": 1, "name": "test", "status": status,
        "conclusion": null, "labels": [LABEL],
        "html_url": "https://github.com/octo-org/app/actions/runs/200/job/2000",
        "started_at": ten_minutes_ago, "completed_at": null,
    });
    *setup
        .github_registrations
        .pages
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = HashMap::from([
        (
            "/repos/octo-org/app/actions/runs?per_page=50".to_owned(),
            json!({ "total_count": 1, "workflow_runs": [run] }),
        ),
        (
            "/repos/octo-org/app/actions/runs/200/jobs?filter=all&per_page=100&page=1".to_owned(),
            json!({ "total_count": 1, "jobs": [job] }),
        ),
    ]);
    let database = &setup.app.database;
    sql(
        database,
        "DELETE FROM settings WHERE key='lastGithubSyncAt'",
    )
    .await?;
    maybe_sync_github(&setup.app).await?;
    let stored: String = sqlx::query_scalar("SELECT status FROM workflow_jobs WHERE id=2000")
        .fetch_one(database)
        .await?;
    anyhow::ensure!(
        stored == status,
        "the setup: the sync stored {stored}, not {status}"
    );
    Ok(())
}

/// Only the periodic sync tells `GridOps` of the job. GitHub's own time for it
/// is ten minutes old, but `GridOps` has only just learned of it, or it waited
/// for an approval until a moment ago: it is new. A job that has been queued for
/// longer stays old, however often a sync reads it again.
#[tokio::test]
async fn a_job_is_new_from_when_gridops_learned_that_it_is_queued() -> Result<()> {
    let mut wrong = Vec::new();
    for what in BOTH {
        for (case, new) in [
            ("learned of a moment ago", true),
            ("approved a moment ago", true),
            ("read again by every sync", false),
        ] {
            let (fleet, runners) = full(what, 2).await?;
            let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
            match case {
                "approved a moment ago" => {
                    synced(setup, "waiting").await?;
                    later(database, 10).await?;
                }
                "read again by every sync" => {
                    synced(setup, "queued").await?;
                    later(database, 3).await?;
                }
                _ => {}
            }
            seen_listening(setup).await?;
            for _ in 0..3 {
                synced(setup, "queued").await?;
            }
            // Last: GitHub's list doesn't have it, so a sync would end it.
            another_run(database, 100, 1).await?;
            for _ in 0..3 {
                fleet.pass().await?;
            }
            assert_eq!(
                number(
                    database,
                    "SELECT COUNT(*) FROM workflow_jobs WHERE id IN (1000,2000) AND status='queued'"
                )
                .await?,
                2,
                "{case}, full {what:?}: the setup, both jobs wait"
            );
            let stay = left(database, &runners).await?.len();
            let expected = if new { 2 } else { 1 };
            if stay != expected {
                wrong.push(format!(
                    "{case}, full {what:?}: {stay} runners stay, not {expected}"
                ));
            }
            fleet.finish().await?;
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    Ok(())
}

/// The runner that stays for a job is one that can take it: not one GitHub shows
/// with another job, though `GridOps` has not heard of that yet.
#[tokio::test]
async fn a_runner_github_shows_busy_is_not_the_one_that_stays_for_a_job() -> Result<()> {
    let mut wrong = Vec::new();
    for what in BOTH {
        for busy in [0, 1] {
            let (fleet, runners) = full(what, 2).await?;
            let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
            seen_listening(setup).await?;
            let path: String = sqlx::query_scalar(
                "SELECT '/orgs/octo-org/actions/runners/'||github_runner_id FROM runners WHERE id=?",
            )
            .bind(&runners[busy])
            .fetch_one(database)
            .await?;
            setup
                .github_registrations
                .runner_answers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get_mut(&path)
                .context("the runner GitHub is asked about")?
                .1["busy"] = json!(true);
            setup
                .app
                .sightings
                .note(&runners[busy], sightings::Shown::Busy);
            plain_job(database, 2000, 3, LABEL).await?;
            another_run(database, 100, 1).await?;
            let stay = until_all_went(&fleet, &runners).await?;
            if stay != [0, 1] {
                wrong.push(format!(
                    "runner {busy} busy, full {what:?}: only {stay:?} stay"
                ));
            }
            fleet.finish().await?;
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    Ok(())
}

/// A plain job is queued while a pass waits for GitHub's word about the runner
/// it chose: that runner could have got the job, so it stays.
#[tokio::test]
async fn a_job_queued_while_github_is_asked_keeps_the_chosen_runner() -> Result<()> {
    let mut wrong = Vec::new();
    for what in BOTH {
        let (fleet, runners) = full(what, 2).await?;
        let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
        seen_listening(setup).await?;
        another_run(database, 100, 1).await?;
        let github = &setup.github_registrations;
        let held = Arc::new(tokio::sync::Barrier::new(2));
        *github
            .lookups_meet
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::clone(&held));
        let asked = || {
            github
                .runners_asked
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .len()
        };
        let arrival = async {
            while asked() == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            plain_job(database, 2000, 0, LABEL).await?;
            held.wait().await;
            // The pass may go on to ask about the other runner.
            *github
                .lookups_meet
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
            anyhow::Ok(())
        };
        let (passed, arrived) =
            tokio::time::timeout(PASS_LIMIT, async { tokio::join!(fleet.pass(), arrival) }).await?;
        passed?;
        arrived?;
        let stay = left(database, &runners).await?;
        if stay != [0, 1] {
            wrong.push(format!("full {what:?}: only {stay:?} stay"));
        }
        fleet.finish().await?;
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    Ok(())
}

/// Two processes decide at once which runner makes room, with one old job
/// waiting: between them they leave the one that the job needs.
#[tokio::test]
async fn two_passes_at_once_leave_the_runner_a_job_needs() -> Result<()> {
    let mut wrong = Vec::new();
    for what in BOTH {
        let (fleet, runners) = full(what, 2).await?;
        let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
        let other = setup.second_reconciler().await?;
        seen_listening(setup).await?;
        for runner in &runners {
            other.sightings.note(runner, sightings::Shown::Listening);
        }
        the_clock_moves(3).await;
        plain_job(database, 2000, 3, LABEL).await?;
        another_run(database, 100, 1).await?;
        another_run(database, 101, 1).await?;
        *setup
            .github_registrations
            .lookups_meet
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some(Arc::new(tokio::sync::Barrier::new(2)));
        fleet.fresh().await?;
        tokio::time::timeout(PASS_LIMIT * 2, async {
            tokio::join!(run_pass(&setup.app), run_pass(&other))
        })
        .await?;
        let gone = number(
            database,
            "SELECT COUNT(*) FROM runners WHERE pool_id='pool-gh' AND target_run_id IS NULL AND deleted_at IS NOT NULL",
        )
        .await?;
        if gone != 1 {
            wrong.push(format!("full {what:?}: {gone} of 2 runners went"));
        }
        other.database.close().await;
        fleet.finish().await?;
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    Ok(())
}
