//! A warm runner is not swapped for a cold one (#405): an idle plain fleet
//! runner gives up its place only to a waiting job that it cannot take itself,
//! which a queued start request on its machine would serve.
//!
//! Whole reconciler passes. GitHub shows the runners as listening, and the
//! clock moves between passes, as the rule for a runner that has only just
//! connected needs (see `idle_eviction_tests`).

use super::blocked_starts::{add_a_pool, removed, waiting_for, warm_fleet};
use super::*;
use crate::idle_eviction_tests::{github_shows_it_idle, the_clock_moves};

/// A pass after `minutes` have gone by, in the database and on the clock a
/// first sighting is counted on.
async fn pass_after(fleet: &Fleet, minutes: i64) -> Result<()> {
    let database = &fleet.setup.app.database;
    later(database, minutes).await?;
    the_clock_moves(u64::try_from(minutes)?).await;
    fleet.pass().await
}

/// A runner of a full pool finished and its place is not free yet, so its
/// replacement waits. No job waits: the idle runner stays.
#[tokio::test]
async fn a_queued_replacement_with_no_waiting_job_removes_no_idle_runner() -> Result<()> {
    let (fleet, runners) = warm_fleet(2, 2, 2).await?;
    let database = &fleet.setup.app.database;
    for runner in &runners {
        github_shows_it_idle(&fleet.setup.github_registrations, database, runner).await?;
    }
    later(database, 5).await?;
    sql(
        database,
        &format!(
            "UPDATE runners SET status='failed' WHERE id='{}'",
            runners[0]
        ),
    )
    .await?;
    for round in 1..=10 {
        pass_after(&fleet, 3).await?;
        assert!(
            !removed(database, &runners[1]).await?,
            "pass {round}: the idle runner was removed"
        );
        if round == 1 {
            assert_eq!(
                waiting_for(database, "pool-gh").await?.len(),
                1,
                "the replacement waits for the finished runner's place"
            );
        }
    }
    fleet.finish().await
}

/// The same while the replacement waits only because the machine already
/// prepares as many runners as it may.
#[tokio::test]
async fn a_replacement_waiting_only_for_the_machines_prepare_limit_removes_no_idle_runner()
-> Result<()> {
    let (fleet, runners) = warm_fleet(3, 5, 1).await?;
    let database = &fleet.setup.app.database;
    assert_eq!(
        waiting_for(database, "pool-gh").await?,
        [Some("machines_busy_preparing".to_owned())],
        "the setup: one runner up, one preparing, one waiting"
    );
    github_shows_it_idle(&fleet.setup.github_registrations, database, &runners[0]).await?;
    later(database, 5).await?;
    for round in 1..=10 {
        pass_after(&fleet, 3).await?;
        assert!(
            !removed(database, &runners[0]).await?,
            "pass {round}: the idle runner was removed"
        );
    }
    fleet.finish().await
}

/// Two pools on a full machine wait for it, and only the other one has a job.
/// The idle runner still leaves, as it does today. Which request then gets the
/// place is admission's order, not this rule's: today it is this pool's own
/// earlier one.
#[tokio::test]
async fn an_idle_runner_on_a_full_machine_still_leaves_when_another_pool_there_waits_with_a_job()
-> Result<()> {
    let (fleet, _) = warm_fleet(2, 2, 0).await?;
    let database = &fleet.setup.app.database;
    sql(database, "UPDATE host_resource_domains SET cpu_millis=1000").await?;
    let (idle, _) = fleet.running().await?;
    add_a_pool(database).await?;
    sql(
        database,
        &format!(
            "{}{}",
            run(101, "pull_request", "topic"),
            job(1010, 101, 1, "other-label")
        ),
    )
    .await?;
    fleet.pass().await?;
    assert_eq!(waiting_for(database, "pool-gh").await?.len(), 1);
    assert_eq!(waiting_for(database, "pool-two").await?.len(), 1);
    // The runner is only given up once GitHub has shown it listening for the
    // whole grace period (#405): a pass sees it, the next one a while later.
    github_shows_it_idle(&fleet.setup.github_registrations, database, &idle).await?;
    pass_after(&fleet, 5).await?;
    assert!(
        !removed(database, &idle).await?,
        "the idle runner went before it had listened for the grace period"
    );
    pass_after(&fleet, 5).await?;
    assert!(
        removed(database, &idle).await?,
        "the idle runner held the machine"
    );
    fleet.finish().await
}
