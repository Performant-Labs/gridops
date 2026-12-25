//! A run doesn't wait without a limit for the place of an idle runner GitHub gives
//! no answer about (#434).

use super::blocked_starts::{job_on, rows_in_service};
use super::queued_jobs::{Full, full, left};
use super::silent_machines::another_run;
use super::two_pools::{pass_with, two_pools};
use super::*;

fn locked<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

async fn path(database: &SqlitePool, runner: &str) -> Result<String> {
    Ok(sqlx::query_scalar(
        "SELECT '/orgs/octo-org/actions/runners/'||github_runner_id FROM runners WHERE id=?",
    )
    .bind(runner)
    .fetch_one(database)
    .await?)
}

/// The question about one of two idle runners hangs in every pass, whichever it is.
/// The other one makes room for the run all the same.
#[tokio::test]
async fn a_question_that_always_hangs_does_not_block_the_other_runners() -> Result<()> {
    for hanging in [0, 1] {
        let (fleet, runners) = full(Full::Pool, 2).await?;
        let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
        seen_listening(setup).await?;
        let stuck = path(database, &runners[hanging]).await?;
        locked(&setup.github_registrations.hangs_about).push(stuck);
        another_run(database, 100, 1).await?;
        for _ in 0..4 {
            // The question that hangs takes the pass's ten seconds.
            tokio::time::timeout(Duration::from_secs(60), async {
                fleet.fresh().await?;
                run_pass(&setup.app).await;
                anyhow::Ok(())
            })
            .await??;
            the_clock_moves(2).await;
        }
        assert_eq!(
            left(database, &runners).await?,
            [hanging],
            "{hanging} hangs"
        );
        fleet.finish().await?;
    }
    Ok(())
}

/// The pool chosen first is full: its one place is held by an idle runner GitHub
/// fails about. The run waits for it, until after ten minutes the other pool, which
/// has room, takes the run's job. The runner stays, and nothing starts beside it.
#[tokio::test]
async fn a_run_goes_to_another_pool_once_the_limit_is_reached() -> Result<()> {
    let fleet = two_pools(0).await?;
    let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
    // The other pool's machine has room here.
    sql(database, "UPDATE host_resource_domains SET cpu_millis=4500").await?;
    sql(
        database,
        "UPDATE runner_pools SET min_count=1 WHERE id='pool-gh'",
    )
    .await?;
    fleet.running().await?;
    sql(
        database,
        "UPDATE runner_pools SET min_count=0 WHERE id='pool-gh'",
    )
    .await?;
    let idle: String = sqlx::query_scalar(
        "SELECT id FROM runners WHERE pool_id='pool-gh' AND target_run_id IS NULL AND deleted_at IS NULL",
    )
    .fetch_one(database)
    .await?;
    let at = path(database, &idle).await?;
    locked(&setup.github_registrations.runner_answers)
        .insert(at.clone(), (500, json!({ "message": "It broke" })));
    locked(&setup.github_registrations.removal_answers)
        .insert(at, (500, json!({ "message": "It broke" })));
    later(database, 5).await?;
    another_run(database, 200, 1).await?;
    let mut served_after = None;
    for minute in 1..=16 {
        later(database, 1).await?;
        the_clock_moves(1).await;
        pass_with(&fleet, 0).await?;
        let there = rows_in_service(database, "pool-two", Some(200)).await?;
        if there > 0 && served_after.is_none() {
            served_after = Some(minute);
        }
        assert_eq!(
            (
                rows_in_service(database, "pool-gh", None).await?,
                rows_in_service(database, "pool-gh", Some(200)).await?
            ),
            (1, 0),
            "minute {minute}: the runner stays, and none starts beside it"
        );
    }
    assert!(
        served_after.is_some_and(|minute| (9..=14).contains(&minute)),
        "the other pool took the run after {served_after:?} minutes"
    );
    fleet.finish().await
}

/// A pool of one: its idle runner on a machine is one GitHub gives no answer about, and
/// a run waits for the Mac, which has no slot. Once GitHub removes that registration, the
/// place it leaves is the run's: the pool's minimum doesn't fill it with a runner that the
/// run would cost too (#453).
#[tokio::test]
async fn the_place_of_an_unanswered_runner_is_kept_for_the_run_on_the_mac() -> Result<()> {
    let (fleet, warm) = super::mixed_pool::mixed(1).await?;
    let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
    super::mixed_pool::linux_off_the_built_in_host(database).await?;
    sql(
        database,
        &format!(
            "UPDATE runner_pools SET idle_timeout_minutes=100000000 WHERE id='pool-gh'; {}{}",
            run(100, "pull_request", "topic"),
            job_on(1000, 100, 20, "macos")
        ),
    )
    .await?;
    super::mixed_pool::mac(setup, 0);
    let at = path(database, &warm).await?;
    locked(&setup.github_registrations.runner_answers)
        .insert(at, (500, json!({ "message": "It broke" })));
    let mut minutes = 0;
    while !super::blocked_starts::removed(database, &warm).await? {
        minutes += 1;
        assert!(minutes <= 20, "the setup: the runner never goes");
        later(database, 1).await?;
        the_clock_moves(1).await;
        fleet.pass().await?;
    }
    assert!(minutes > 5, "the setup: it went after {minutes} minutes");
    for _ in 0..4 {
        super::mixed_pool::round(&fleet).await?;
    }
    assert_eq!(
        (
            setup.app.kept_places.run("pool-gh"),
            super::mixed_pool::plain_ever(database).await?
        ),
        (Some(100), 1),
        "(the run that keeps the place, plain runners so far)"
    );
    fleet.finish().await
}
