//! A warm runner is not swapped for a cold one (#405): an idle plain fleet
//! runner gives up its place only to a waiting job that it cannot take itself,
//! which a queued start request on its machine would serve.
//!
//! Whole reconciler passes. GitHub shows the runners as listening, and the
//! clock moves between passes, as the rule for a runner that has only just
//! connected needs (see `idle_eviction_tests`).

use super::blocked_starts::{removed, waiting_for, warm_fleet};
use super::queued_jobs::{Full, full, left};
use super::silent_machines::another_run;
use super::*;
use crate::idle_eviction_tests::a_job_of_another_pool_waits;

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
    later(database, 5).await?;
    seen_listening(&fleet.setup).await?;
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

/// A job of another pool waits, but only because the machine already prepares as
/// many runners as it may: the place of the idle runner would not help it.
#[tokio::test]
async fn a_job_waiting_only_for_the_machines_prepare_limit_removes_no_idle_runner() -> Result<()> {
    let (fleet, runners) = warm_fleet(3, 5, 1).await?;
    let database = &fleet.setup.app.database;
    a_job_of_another_pool_waits(database).await?;
    fleet.pass().await?;
    stays_while_the_prepare_limit_holds(&fleet, &runners[0]).await?;
    fleet.finish().await
}

/// The same with a second machine, which has room but is at its limit, while the
/// idle runner's own machine is full. The job waits for the first, so the full
/// one gives up nothing.
#[tokio::test]
async fn a_job_waiting_for_one_machines_prepare_limit_removes_no_idle_runner_of_a_full_one()
-> Result<()> {
    let (mut fleet, runners) = warm_fleet(1, 5, 1).await?;
    sql(
        &fleet.setup.app.database,
        "UPDATE host_resource_domains SET cpu_millis=1000",
    )
    .await?;
    fleet.add_machine(2, 8_000).await?;
    let database = &fleet.setup.app.database;
    sql(
        database,
        "UPDATE runner_pools SET min_count=3,desired_count=3 WHERE id='pool-gh'",
    )
    .await?;
    fleet.pass().await?;
    a_job_of_another_pool_waits(database).await?;
    fleet.pass().await?;
    stays_while_the_prepare_limit_holds(&fleet, &runners[0]).await?;
    fleet.finish().await
}

/// The job of `pool-two` waits for a prepare to end, and `idle` stays as long as
/// it does: past the grace period of a runner that listens.
async fn stays_while_the_prepare_limit_holds(fleet: &Fleet, idle: &str) -> Result<()> {
    let database = &fleet.setup.app.database;
    seen_listening(&fleet.setup).await?;
    for round in 1..=3 {
        assert_eq!(
            waiting_for(database, "pool-gh").await?.len(),
            1,
            "round {round}: a request of the idle runner's own pool waits too, else none is looked at"
        );
        assert_eq!(
            waiting_for(database, "pool-two").await?,
            [Some("machines_busy_preparing".to_owned())],
            "round {round}: why the job's start request waits"
        );
        pass_after(fleet, 2).await?;
        assert!(
            !removed(database, idle).await?,
            "pass {round}: the idle runner was removed"
        );
    }
    Ok(())
}

/// A runner GitHub shows offline is not a warm one: past the limits for its
/// connection it leaves for the pool's own replacement too, though no job waits.
/// Else dead runners would hold a full machine for ever.
#[tokio::test]
async fn an_offline_runner_leaves_for_a_replacement_though_no_job_waits() -> Result<()> {
    let (fleet, runners) = warm_fleet(2, 2, 2).await?;
    let database = &fleet.setup.app.database;
    later(database, 11).await?;
    sql(
        database,
        &format!(
            "UPDATE runners SET status='failed' WHERE id='{}'",
            runners[0]
        ),
    )
    .await?;
    github_shows(&fleet.setup, "offline", false).await?;
    pass_after(&fleet, 1).await?;
    assert!(
        !removed(database, &runners[1]).await?,
        "it was first seen offline just now"
    );
    pass_after(&fleet, 3).await?;
    assert!(
        removed(database, &runners[1]).await?,
        "a dead runner held the machine"
    );
    fleet.finish().await
}

/// Nothing scales a manual pool for a job, but GitHub gives its runners jobs all
/// the same: one that waits behind the pool's own start request counts, and a
/// request without one does not.
#[tokio::test]
async fn an_idle_runner_leaves_for_a_manual_pools_request_only_with_a_job_behind_it() -> Result<()>
{
    for job_waits in [false, true] {
        let (fleet, runners) = warm_fleet(1, 5, 1).await?;
        let database = &fleet.setup.app.database;
        sql(database, "UPDATE host_resource_domains SET cpu_millis=1000").await?;
        a_job_of_another_pool_waits(database).await?;
        sql(
            database,
            "UPDATE runner_pools SET autoscaling_enabled=0,min_count=1,desired_count=1 WHERE id='pool-two';
             UPDATE runner_pools SET min_count=2,desired_count=2 WHERE id='pool-gh';",
        )
        .await?;
        if !job_waits {
            sql(
                database,
                "UPDATE workflow_jobs SET status='completed' WHERE id=9000",
            )
            .await?;
        }
        fleet.pass().await?;
        assert_eq!(waiting_for(database, "pool-two").await?.len(), 1);
        github_shows(&fleet.setup, "online", false).await?;
        pass_after(&fleet, 5).await?;
        pass_after(&fleet, 5).await?;
        assert_eq!(
            removed(database, &runners[0]).await?,
            job_waits,
            "a job waits in the manual pool: {job_waits}"
        );
        fleet.finish().await?;
    }
    Ok(())
}

/// Two manual pools could run the waiting job, and only the second has a runner
/// coming for it: the job counts there.
#[tokio::test]
async fn a_job_two_manual_pools_could_run_counts_where_a_request_waits_for_it() -> Result<()> {
    let (fleet, runners) = warm_fleet(1, 5, 1).await?;
    let database = &fleet.setup.app.database;
    sql(database, "UPDATE host_resource_domains SET cpu_millis=1000").await?;
    a_job_of_another_pool_waits(database).await?;
    sql(
        database,
        r#"UPDATE runner_pools SET autoscaling_enabled=0,min_count=1,desired_count=1 WHERE id='pool-two';
           UPDATE runner_pools SET min_count=2,desired_count=2 WHERE id='pool-gh';
           INSERT INTO runner_pools (id,installation_id,name,scope,image,provider,providers,labels,docker_image,tart_image,desired_count,min_count,max_count,idle_timeout_minutes,autoscaling_enabled,created_at,updated_at)
             VALUES ('pool-first',1,'pool-first','organization','runner:latest','docker','["docker"]','["other-label"]','runner:latest','',0,0,5,1440,0,5,5);"#,
    )
    .await?;
    fleet.pass().await?;
    assert_eq!(waiting_for(database, "pool-two").await?.len(), 1);
    github_shows(&fleet.setup, "online", false).await?;
    pass_after(&fleet, 5).await?;
    pass_after(&fleet, 5).await?;
    assert!(removed(database, &runners[0]).await?);
    fleet.finish().await
}

/// One of two warm runners went for a run's request, and its place is on its way
/// back. That request, though a job waits behind it, gives the other runner no
/// reason to go, and neither does the request for the pool's minimum (#409).
#[tokio::test]
async fn a_request_whose_place_is_coming_back_wants_no_other_runners_place() -> Result<()> {
    let (fleet, runners) = full(Full::Machine, 2).await?;
    let app = &fleet.setup.app;
    seen_listening(&fleet.setup).await?;
    another_run(&app.database, 100, 1).await?;
    fleet.pass().await?;
    let [stays] = left(&app.database, &runners).await?[..] else {
        anyhow::bail!("the setup: one warm runner goes for the run");
    };
    let machine = gridops_core::fleet::warm_runner::machine_of(&app.database, &runners[stays])
        .await?
        .context("the runner is placed on a machine")?;
    let on_machine =
        gridops_core::fleet::warm_runner::queued_requests_on(&app.database, &machine).await?;
    app.demands.begin_pass().await;
    let demand = app
        .demands
        .of(&app.database, "pool-gh", 1, &app.sightings.last_shown())
        .await?;
    assert!(
        demand.queued_starts.iter().any(|start| start.for_a_job
            && on_machine
                .iter()
                .any(|request| request.runner == start.runner)),
        "the setup: the run's request still waits for the machine: {on_machine:?}"
    );
    assert!(
        wanted_place(
            app,
            "pool-gh",
            &runners[stays],
            true,
            &mut std::collections::HashMap::new()
        )
        .await?
        .is_none(),
        "a second warm runner for one place"
    );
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
    a_job_of_another_pool_waits(database).await?;
    fleet.pass().await?;
    assert_eq!(waiting_for(database, "pool-gh").await?.len(), 1);
    assert_eq!(waiting_for(database, "pool-two").await?.len(), 1);
    // The runner is only given up once GitHub has shown it listening for the
    // whole grace period (#405): a pass sees it, the next one a while later.
    github_shows(&fleet.setup, "online", false).await?;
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

/// The pool is full of warm plain runners, and two jobs of a run wait. Each gets the place of
/// one of them, also when the pool has a request open for each job (#472), and the third stays.
#[tokio::test]
async fn two_warm_runners_make_way_for_the_two_jobs_of_a_run() -> Result<()> {
    for first in [false, true] {
        let (fleet, runners) = warm_fleet(3, 3, 3).await?;
        let database = &fleet.setup.app.database;
        sql(
            database,
            &format!(
                r#"UPDATE pool_execution_profiles SET placement='machines',config_json='{{"first_on_shared_machines":{first}}}';
                   UPDATE runner_pools SET min_count=0 WHERE id='pool-gh'"#
            ),
        )
        .await?;
        later(database, PAST_GRACE).await?;
        seen_listening(&fleet.setup).await?;
        sql(database, &waiting_run(100, 2, 3)).await?;
        for _ in 0..8 {
            super::mixed_pool::round(&fleet).await?;
        }
        let mut gone = 0;
        for runner in &runners {
            gone += i64::from(removed(database, runner).await?);
        }
        let placed = super::two_pools::placed_for_the_run(database).await?;
        assert_eq!((placed, gone), (2, 2), "first: {first}");
        fleet.finish().await?;
    }
    Ok(())
}
