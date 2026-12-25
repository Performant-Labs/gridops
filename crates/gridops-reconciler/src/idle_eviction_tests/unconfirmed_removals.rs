//! An idle runner that a pool can do without is removed only once GitHub removed
//! its registration, or no longer has it: when GitHub answers with an error, it may
//! have a job that `GridOps` does not know of yet (#452). A long outage does not
//! keep an operator from pausing a pool or switching the built-in host off.
//!
//! On the built-in host, by whole passes.

use super::*;

/// Why a pass wants a runner of `ci` gone, and the change that brings it about.
const SURPLUS: [(&str, &str); 3] = [
    (
        "a smaller pool",
        "UPDATE runner_pools SET min_count=0,desired_count=0 WHERE id='ci'",
    ),
    (
        "a changed pool",
        "UPDATE runner_pools SET configuration_version=configuration_version+1 WHERE id='ci'",
    ),
    (
        "a runner whose run is over",
        "INSERT INTO workflow_runs (id,repository_id,workflow_name,run_number,event,status,conclusion,head_sha,html_url,github_created_at,github_updated_at,created_at,updated_at)
           VALUES (77,10,'CI',1,'push','completed','success','abc','https://github.com/octo-org/app/actions/runs/77',1,1,1,1);
         UPDATE runners SET target_run_id=77,target_run_label='ci--run-77' WHERE pool_id='ci';",
    ),
];

/// The operator wants every runner of `ci` gone.
const SWITCHED_OFF: [(&str, &str); 2] = [
    (
        "a paused pool",
        "UPDATE runner_pools SET paused=1 WHERE id='ci'",
    ),
    (
        "the built-in host off",
        "UPDATE settings SET value='false' WHERE key='builtinRunnerHostEnabled'",
    ),
];

/// The pool `ci` with `count` idle runners that have been online for five minutes.
async fn idle(count: i64) -> Result<(Setup, Vec<Listed>)> {
    let setup = built_in("organization", "NULL", count).await?;
    pass(&setup).await?;
    let started = ci_runners(&setup).await?;
    anyhow::ensure!(started.len() == usize::try_from(count)?, "{started:?}");
    wait(&setup.app.database, 5).await?;
    Ok((setup, started))
}

/// GitHub answers `status` when asked to remove `runner`; never, for 0.
fn removal_answers(setup: &Setup, runner: &Listed, status: u16, message: &str) {
    locked(&setup.github_registrations.removal_answers)
        .insert(runner.path.clone(), (status, json!({ "message": message })));
}

fn removes_again(setup: &Setup) {
    locked(&setup.github_registrations.removal_answers).clear();
}

async fn in_service(setup: &Setup, runner_: &Listed) -> Result<bool> {
    Ok(runner(&setup.app.database, &runner_.id).await?.in_service)
}

async fn container_runs(setup: &Setup, runner: &Listed) -> Result<bool> {
    Ok(!container_removed(setup, runner).await?)
}

/// The manager was asked to remove the runner's container.
async fn container_removed(setup: &Setup, runner: &Listed) -> Result<bool> {
    let container: Option<String> =
        sqlx::query_scalar("SELECT container_id FROM runners WHERE id=?")
            .bind(&runner.id)
            .fetch_one(&setup.app.database)
            .await?;
    let container = container.context("the runner's container")?;
    Ok(locked(&setup.manager.removed).contains(&container))
}

async fn minutes(setup: &Setup, minutes: usize) -> Result<()> {
    for _ in 0..minutes {
        wait(&setup.app.database, 1).await?;
        pass(setup).await?;
    }
    Ok(())
}

/// However long GitHub fails, the runner and its container stay; it goes in the
/// first pass in which GitHub removes it.
#[tokio::test]
async fn a_surplus_runner_stays_while_github_answers_with_an_error() -> Result<()> {
    for (why, change) in SURPLUS {
        let (setup, started) = idle(1).await?;
        sql(&setup.app.database, change).await?;
        for status in [500, 403, 429] {
            removal_answers(&setup, &started[0], status, "It broke");
            minutes(&setup, 7).await?;
            assert!(in_service(&setup, &started[0]).await?, "{why}, {status}");
            assert!(
                container_runs(&setup, &started[0]).await?,
                "{why}, {status}"
            );
        }
        removes_again(&setup);
        minutes(&setup, 1).await?;
        assert!(!in_service(&setup, &started[0]).await?, "{why}");
        setup.finish().await?;
    }
    Ok(())
}

/// The answer that is lost, and the one that takes too long, are no proof either.
#[tokio::test]
async fn a_surplus_runner_stays_when_github_gives_no_answer() -> Result<()> {
    let (setup, started) = idle(1).await?;
    removal_answers(&setup, &started[0], 0, "");
    sql(&setup.app.database, SURPLUS[0].1).await?;
    pass(&setup).await?;
    assert!(in_service(&setup, &started[0]).await?);
    assert!(container_runs(&setup, &started[0]).await?);
    setup.finish().await
}

/// Moving a runner to a repository with work asks the same way.
#[tokio::test]
async fn rebalancing_keeps_a_runner_github_answers_about_with_an_error() -> Result<()> {
    let setup = built_in("repository", "10", 1).await?;
    let database = &setup.app.database;
    sql(
        database,
        &format!(
            "INSERT INTO runner_pool_repositories (pool_id,repository_id,created_at) VALUES ('ci',10,1),('ci',11,2);
             {}",
            queued_job(30, 11, r#"["ci"]"#)
        ),
    )
    .await?;
    pass(&setup).await?;
    let started = ci_runners(&setup).await?;
    job_completed(database, 30).await?;
    sql(database, &queued_job(31, 10, r#"["ci"]"#)).await?;
    wait(database, 5).await?;
    removal_answers(&setup, &started[0], 500, "It broke");
    minutes(&setup, 3).await?;
    assert!(in_service(&setup, &started[0]).await?);
    assert!(container_runs(&setup, &started[0]).await?);
    removes_again(&setup);
    minutes(&setup, 1).await?;
    assert!(!in_service(&setup, &started[0]).await?);
    setup.finish().await
}

/// GitHub answers 404 both for a registration it no longer has and for what the
/// app may not see. Its list of runners tells them apart.
#[tokio::test]
async fn a_registration_counts_as_gone_only_if_githubs_list_lacks_it_too() -> Result<()> {
    for (list, stays) in [(None, true), (Some(true), true), (Some(false), false)] {
        let (setup, started) = idle(1).await?;
        let gone = &started[0];
        removal_answers(&setup, gone, 404, "Not Found");
        if let Some(listed) = list {
            let id: i64 = gone.path.rsplit('/').next().context("its id")?.parse()?;
            let (id, name) = if listed {
                (id, gone.name.as_str())
            } else {
                (id + 1_000, "another-runner")
            };
            *locked(&setup.github_registrations.listed_runners) = vec![
                json!({ "id": id, "name": name, "os": "Linux", "status": "online", "busy": false, "labels": [] }),
            ];
        }
        sql(&setup.app.database, SURPLUS[0].1).await?;
        minutes(&setup, 2).await?;
        assert_eq!(in_service(&setup, gone).await?, stays, "listed: {list:?}");
        setup.finish().await?;
    }
    Ok(())
}

/// One runner GitHub fails about does not keep the other surplus ones in service.
#[tokio::test]
async fn a_runner_github_fails_about_does_not_keep_the_others() -> Result<()> {
    for (why, change, left) in [
        (
            "a smaller pool",
            "UPDATE runner_pools SET min_count=1,desired_count=1 WHERE id='ci'",
            1,
        ),
        (SURPLUS[1].0, SURPLUS[1].1, 1),
    ] {
        for failing in 0..3 {
            let (setup, started) = idle(3).await?;
            removal_answers(&setup, &started[failing], 500, "It broke");
            sql(&setup.app.database, change).await?;
            minutes(&setup, 8).await?;
            let mut old = Vec::new();
            for (index, runner) in started.iter().enumerate() {
                if in_service(&setup, runner).await? {
                    old.push(index);
                }
            }
            assert_eq!(old.len(), left, "{why}: {old:?}");
            assert_eq!(old, [failing], "{why}");
            setup.finish().await?;
        }
    }
    Ok(())
}

async fn told(setup: &Setup, runner: &Listed) -> Result<Vec<String>> {
    Ok(sqlx::query_scalar(
        "SELECT level FROM runner_events WHERE runner_id=? AND event='runner.removed_unconfirmed'",
    )
    .bind(&runner.id)
    .fetch_all(&setup.app.database)
    .await?)
}

/// An operator who pauses a pool or switches the host off waits ten minutes for
/// GitHub, not longer, and is told that the runner went without its answer.
#[tokio::test]
async fn an_outage_holds_up_an_operator_for_ten_minutes_at_most() -> Result<()> {
    for (why, change) in SWITCHED_OFF {
        for status in [500, 429] {
            let (setup, started) = idle(1).await?;
            removal_answers(&setup, &started[0], status, "It broke");
            sql(&setup.app.database, change).await?;
            minutes(&setup, 9).await?;
            assert!(in_service(&setup, &started[0]).await?, "{why}, {status}");
            assert!(
                container_runs(&setup, &started[0]).await?,
                "{why}, {status}"
            );
            assert_eq!(told(&setup, &started[0]).await?, Vec::<String>::new());
            minutes(&setup, 4).await?;
            assert!(!in_service(&setup, &started[0]).await?, "{why}, {status}");
            assert!(
                container_removed(&setup, &started[0]).await?,
                "{why}, {status}"
            );
            assert_eq!(
                told(&setup, &started[0]).await?,
                ["warning"],
                "{why}, {status}"
            );
            setup.finish().await?;
        }
    }
    Ok(())
}

/// Past the limit too, one that an open job names stays, and so does one GitHub
/// says is running a job.
#[tokio::test]
async fn a_runner_with_a_job_stays_past_the_limit() -> Result<()> {
    for (why, change) in SWITCHED_OFF {
        let (setup, started) = idle(2).await?;
        let database = &setup.app.database;
        sql(database, &queued_job(30, 11, r#"["ci"]"#)).await?;
        job_started_on(database, 30, &started[0].name).await?;
        removal_answers(&setup, &started[0], 500, "It broke");
        removal_answers(
            &setup,
            &started[1],
            422,
            "Runner is currently running a job and cannot be deleted.",
        );
        sql(database, change).await?;
        minutes(&setup, 20).await?;
        for runner in &started {
            assert!(in_service(&setup, runner).await?, "{why}: {runner:?}");
            assert!(container_runs(&setup, runner).await?, "{why}: {runner:?}");
        }
        setup.finish().await?;
    }
    Ok(())
}

/// GitHub hangs on two runners in every pass, so there may be no time to ask about a
/// third, `with_job`. That it was not asked is no reason to remove it: it has a job.
/// The two go after the limit.
async fn only_what_github_was_asked_about_goes(order: usize, with_job: usize) -> Result<()> {
    let (why, change) = SWITCHED_OFF[order];
    let (setup, started) = idle(3).await?;
    for runner in &started {
        removal_answers(&setup, runner, 0, "");
    }
    removal_answers(
        &setup,
        &started[with_job],
        422,
        "Runner is currently running a job and cannot be deleted.",
    );
    sql(&setup.app.database, change).await?;
    for _ in 0..5 {
        wait(&setup.app.database, 5).await?;
        pass(&setup).await?;
    }
    for (index, runner) in started.iter().enumerate() {
        assert_eq!(
            in_service(&setup, runner).await?,
            index == with_job,
            "{why}, {index} of {with_job}"
        );
    }
    setup.finish().await
}

#[tokio::test]
async fn no_runner_of_a_paused_pool_goes_unless_github_was_asked_about_it() -> Result<()> {
    only_what_github_was_asked_about_goes(0, 2).await
}

#[tokio::test]
async fn no_runner_of_the_built_in_host_goes_unless_github_was_asked_about_it() -> Result<()> {
    only_what_github_was_asked_about_goes(1, 0).await
}

/// A job starts on the runner while GitHub hangs, in the very pass in which the limit
/// is reached: the runner stays.
#[tokio::test]
async fn a_runner_that_gets_a_job_while_github_hangs_stays_past_the_limit() -> Result<()> {
    let (setup, started) = idle(1).await?;
    removal_answers(&setup, &started[0], 500, "It broke");
    sql(&setup.app.database, SWITCHED_OFF[0].1).await?;
    minutes(&setup, 9).await?;
    removal_answers(&setup, &started[0], 0, "");
    wait(&setup.app.database, 5).await?;
    let job = async {
        // The pass has read the runner by then, and still waits for GitHub.
        tokio::time::sleep(Duration::from_millis(700)).await;
        sql(
            &setup.app.database,
            "UPDATE runners SET busy=1,status='busy' WHERE pool_id='ci'",
        )
        .await
    };
    let (passed, set) = tokio::join!(pass(&setup), job);
    passed?;
    set?;
    assert!(in_service(&setup, &started[0]).await?);
    assert!(container_runs(&setup, &started[0]).await?);
    setup.finish().await
}

/// A surplus runner that can't go does not leave the pool draining: a pool in that
/// state gets no machine, not even for a run.
#[tokio::test]
async fn a_pool_does_not_drain_for_ever_because_of_a_runner_that_stays() -> Result<()> {
    let (setup, started) = idle(1).await?;
    removal_answers(&setup, &started[0], 403, "Resource not accessible");
    sql(&setup.app.database, SURPLUS[0].1).await?;
    minutes(&setup, 2).await?;
    let state: String = sqlx::query_scalar("SELECT state FROM runner_pools WHERE id='ci'")
        .fetch_one(&setup.app.database)
        .await?;
    assert!(in_service(&setup, &started[0]).await?);
    assert_eq!(state, "active");
    setup.finish().await
}

/// The first pool's runner, which GitHub hangs on, does not keep a later pool from
/// shrinking.
#[tokio::test]
async fn a_hanging_runner_does_not_keep_another_pool_from_shrinking() -> Result<()> {
    let (setup, started) = idle(3).await?;
    let database = &setup.app.database;
    let (last, first) = started.split_last().context("three runners")?;
    // A pool that comes later in every pass gets the third runner.
    sql(
        database,
        &format!(
            r#"INSERT INTO runner_pools (id,installation_id,name,scope,image,provider,providers,labels,docker_image,tart_image,desired_count,min_count,max_count,autoscaling_enabled,created_at,updated_at)
                 VALUES ('later',1,'later','organization','runner:latest','docker','["docker"]','["later"]','runner:latest','',0,0,5,1,99,99);
               UPDATE runners SET pool_id='later' WHERE id='{}';
               {}"#,
            last.id, SURPLUS[0].1
        ),
    )
    .await?;
    for runner in first {
        removal_answers(&setup, runner, 0, "");
    }
    minutes(&setup, 4).await?;
    assert!(!in_service(&setup, last).await?);
    for runner in first {
        assert!(in_service(&setup, runner).await?);
    }
    setup.finish().await
}

/// A runner that can't go because GitHub never confirms it is named to the operator,
/// once.
#[tokio::test]
async fn the_operator_is_told_of_a_runner_that_cannot_go() -> Result<()> {
    let (setup, started) = idle(1).await?;
    removal_answers(&setup, &started[0], 403, "Resource not accessible");
    sql(&setup.app.database, SURPLUS[0].1).await?;
    let told = async || -> Result<i64> {
        Ok(sqlx::query_scalar(
            "SELECT COUNT(*) FROM runner_events WHERE event='runner.removal_unconfirmed'",
        )
        .fetch_one(&setup.app.database)
        .await?)
    };
    minutes(&setup, 9).await?;
    assert_eq!(told().await?, 0);
    minutes(&setup, 10).await?;
    assert_eq!(told().await?, 1);
    assert!(in_service(&setup, &started[0]).await?);
    setup.finish().await
}

/// Past the limit the manager can't remove the container: the runner stays, and
/// nobody is told that it went before it has.
#[tokio::test]
async fn a_removal_past_the_limit_is_told_once_it_is_done() -> Result<()> {
    let (setup, started) = idle(1).await?;
    removal_answers(&setup, &started[0], 500, "It broke");
    sql(&setup.app.database, SWITCHED_OFF[0].1).await?;
    setup.manager.removal_fails.store(true, Ordering::SeqCst);
    minutes(&setup, 15).await?;
    assert!(in_service(&setup, &started[0]).await?);
    assert_eq!(told(&setup, &started[0]).await?, Vec::<String>::new());
    setup.manager.removal_fails.store(false, Ordering::SeqCst);
    minutes(&setup, 2).await?;
    assert!(!in_service(&setup, &started[0]).await?);
    assert_eq!(told(&setup, &started[0]).await?, ["warning"]);
    setup.finish().await
}

/// Time in which nobody wanted the runner gone does not count.
#[tokio::test]
async fn a_pool_that_runs_again_starts_the_limit_again() -> Result<()> {
    let (setup, started) = idle(1).await?;
    let database = &setup.app.database;
    removal_answers(&setup, &started[0], 500, "It broke");
    sql(database, SWITCHED_OFF[0].1).await?;
    minutes(&setup, 8).await?;
    sql(database, "UPDATE runner_pools SET paused=0 WHERE id='ci'").await?;
    minutes(&setup, 3).await?;
    sql(database, SWITCHED_OFF[0].1).await?;
    minutes(&setup, 8).await?;
    assert!(in_service(&setup, &started[0]).await?);
    minutes(&setup, 5).await?;
    assert!(!in_service(&setup, &started[0]).await?);
    setup.finish().await
}

/// GitHub never answers a removal. However many runners have ended, a pass waits
/// for a few seconds only, and so does the next one, which tries again; the runners
/// go, and their registrations are noted.
#[tokio::test]
async fn removals_github_never_answers_do_not_hold_up_a_pass() -> Result<()> {
    let (setup, started) = idle(6).await?;
    for runner in &started {
        removal_answers(&setup, runner, 0, "");
    }
    locked(&setup.manager.running).clear();
    for _ in 0..2 {
        // Within `PASS_LIMIT`.
        pass(&setup).await?;
        for runner in &started {
            assert!(!in_service(&setup, runner).await?, "{runner:?}");
        }
        let noted: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM github_runner_cleanup")
            .fetch_one(&setup.app.database)
            .await?;
        assert_eq!(noted, 6);
    }
    setup.finish().await
}

/// A runner that failed has no job left to lose: it goes whatever GitHub says.
#[tokio::test]
async fn a_failed_runner_goes_though_github_answers_with_an_error() -> Result<()> {
    let (setup, started) = idle(1).await?;
    removal_answers(&setup, &started[0], 500, "It broke");
    locked(&setup.manager.running).clear();
    pass(&setup).await?;
    assert!(!in_service(&setup, &started[0]).await?);
    setup.finish().await
}
