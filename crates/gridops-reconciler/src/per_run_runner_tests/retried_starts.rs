//! The turn of a runner whose start failed (#409). Its replacement stands where
//! the failed request stood, also when the room it left is given away between two
//! passes, or a run that waits is overtaken.
//!
//! And the turn of a run that no warm runner can make room for: the place that
//! comes free next is its.
//!
//! Whole reconciler passes on the real database file, on the fleet machine of
//! the parent module: one platform, on machines only, for the organization.

use super::blocked_starts::{number, warm_fleet};
use super::place_kept::{answers_wait_for, asked, placed, placement_of, plain_requests, stuck};
use super::plain_behind_runs::{machine, plain_jobs, serve, taken};
use super::silent_machines::another_run;
use super::*;

/// The newest placement's prepare fails as nothing is the machine's fault, so
/// that the machine stays in use however often it happens (#339).
async fn prepare_fails(fleet: &Fleet) -> Result<()> {
    let placement = *placements(fleet).await?.last().context("a placement")?;
    fleet
        .failed(
            placement,
            "prepare_environment",
            FailureCode::ControlPlane,
            None,
        )
        .await
}

/// Run 100 is being prepared, one at a time; two younger plain requests and a
/// younger run wait.
async fn run_before_two_plain_jobs_and_a_run() -> Result<Fleet> {
    let fleet = machine(1, &waiting_run(100, 1, 8)).await?;
    let database = &fleet.setup.app.database;
    fleet.pass().await?;
    assert_eq!(taken(database).await?, [Some(100)], "the setup");
    sql(database, &plain_jobs(&[6, 5])).await?;
    another_run(database, 101, 4).await?;
    fleet.pass().await?;
    assert_eq!(plain_requests(database).await?, 2, "the setup");
    Ok(fleet)
}

/// The run's replacement is placed first, in the pass that finds the failure.
#[tokio::test]
async fn a_run_whose_start_failed_keeps_its_turn() -> Result<()> {
    let fleet = run_before_two_plain_jobs_and_a_run().await?;
    let database = &fleet.setup.app.database;
    prepare_fails(&fleet).await?;
    fleet.pass().await?;
    assert_eq!(taken(database).await?, [Some(100), Some(100)]);
    serve(&fleet).await?;
    assert_eq!(
        taken(database).await?,
        [Some(100), Some(100), None, None, Some(101)]
    );
    fleet.finish().await
}

/// So it is when a worker gives the room away before the next pass: the one that
/// starts prepared runners, and the one that refills finished runners' places.
#[tokio::test]
async fn and_keeps_it_between_two_passes() -> Result<()> {
    let mut wrong = Vec::new();
    for ends in [false, true] {
        let fleet = machine(if ends { 1 } else { 2 }, &waiting_run(102, 1, 9)).await?;
        let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
        let earlier = if ends {
            fleet.running().await?.1
        } else {
            fleet.pass().await?;
            fleet.newest().await?.1
        };
        another_run(database, 100, 8).await?;
        fleet.pass().await?;
        sql(database, &plain_jobs(&[6, 5, 4])).await?;
        if ends {
            sql(
                database,
                &format!(
                    "UPDATE workflow_jobs SET status='completed',conclusion='success' WHERE run_id=102;
                     UPDATE runners SET status='failed',updated_at={} WHERE target_run_id=102",
                    now_millis()
                ),
            )
            .await?;
        }
        fleet.pass().await?;
        assert_eq!(plain_requests(database).await?, 3, "the setup");
        assert_eq!(taken(database).await?, [Some(102), Some(100)], "the setup");
        prepare_fails(&fleet).await?;
        fleet.fresh().await?;
        if ends {
            fleet.cleaned(earlier).await?;
            fleet::end_tick(&setup.app, now_millis()).await?;
        } else {
            fleet.prepared(earlier).await?;
            fleet::start_prepared(&setup.app).await?;
        }
        let order = taken(database).await?;
        if order.get(2) != Some(&Some(100)) {
            wrong.push(format!("a finished runner's place: {ends}: {order:?}"));
        }
        fleet.finish().await?;
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    Ok(())
}

/// A plain job older than the run keeps its turn before it in the same way.
#[tokio::test]
async fn an_older_plain_job_whose_start_failed_goes_before_a_younger_run() -> Result<()> {
    let fleet = machine(1, &plain_jobs(&[8])).await?;
    let database = &fleet.setup.app.database;
    fleet.pass().await?;
    another_run(database, 100, 5).await?;
    fleet.pass().await?;
    assert_eq!(taken(database).await?, [None], "the setup");
    prepare_fails(&fleet).await?;
    fleet.pass().await?;
    assert_eq!(taken(database).await?, [None, None]);
    serve(&fleet).await?;
    assert_eq!(taken(database).await?, [None, None, Some(100)]);
    fleet.finish().await
}

/// Without a run that waits, the replacement of a plain runner goes behind the
/// requests that wait, as before #409.
#[tokio::test]
async fn without_a_run_a_failed_start_goes_to_the_end_of_the_queue() -> Result<()> {
    let fleet = machine(1, &plain_jobs(&[8, 6, 5])).await?;
    let database = &fleet.setup.app.database;
    fleet.pass().await?;
    assert_eq!(plain_requests(database).await?, 2, "the setup");
    prepare_fails(&fleet).await?;
    fleet.pass().await?;
    assert_eq!(taken(database).await?.len(), 2, "one was placed");
    assert_eq!(
        number(
            database,
            "SELECT COUNT(*) FROM workload_intents WHERE status='queued' AND retry_of_placement_id IS NOT NULL
                AND created_at=(SELECT created_at FROM fleet_operations o WHERE o.id=workload_intents.id)"
        )
        .await?,
        1,
        "the replacement waits, as young as it is"
    );
    fleet.finish().await
}

/// A replacement no machine takes is waited for as long as any request: the ten
/// minutes don't count from the request whose turn it has.
#[tokio::test]
async fn a_replacement_with_an_old_turn_is_not_given_up_early() -> Result<()> {
    let fleet = run_before_two_plain_jobs_and_a_run().await?;
    let database = &fleet.setup.app.database;
    sql(
        database,
        &format!(
            "UPDATE workload_intents SET created_at=created_at-{} WHERE status='admitted';
             UPDATE host_resource_domains SET cpu_millis=0",
            11 * MINUTE
        ),
    )
    .await?;
    prepare_fails(&fleet).await?;
    for _ in 0..2 {
        fleet.pass().await?;
    }
    assert_eq!(
        number(
            database,
            "SELECT COUNT(*) FROM workload_intents WHERE status='queued' AND retry_of_placement_id IS NOT NULL
                AND created_at=(SELECT MIN(created_at) FROM workload_intents)"
        )
        .await?,
        1,
        "the replacement waits, first in the queue"
    );
    fleet.finish().await
}

/// A start that fails every time has its turn three times, then the next in the
/// queue is served before the run asks again.
#[tokio::test]
async fn a_start_that_always_fails_lets_the_next_job_go_after_three_attempts() -> Result<()> {
    let fleet = run_before_two_plain_jobs_and_a_run().await?;
    let database = &fleet.setup.app.database;
    for _ in 0..3 {
        prepare_fails(&fleet).await?;
        fleet.pass().await?;
    }
    assert_eq!(
        taken(database).await?,
        [Some(100), Some(100), Some(100), None]
    );
    fleet.finish().await
}

/// A full pool on a full machine: one place is stuck and the other has a warm
/// runner that GitHub shows with a job, so it can't go. Run 100 waits, and the
/// pool's minimum is one short. Answers the stuck runner.
async fn no_warm_runner_can_go() -> Result<(Fleet, String)> {
    let (fleet, runners) = warm_fleet(2, 2, 2).await?;
    let database = &fleet.setup.app.database;
    switch(database, true).await?;
    sql(database, "UPDATE host_resource_domains SET cpu_millis=2000").await?;
    later(database, 5).await?;
    stuck(database, &runners[0]).await?;
    github_shows(&fleet.setup, "online", true).await?;
    another_run(database, 100, 5).await?;
    Ok((fleet, runners[0].clone()))
}

/// The stuck place comes free while the pass asks GitHub about the warm runner:
/// the plain start behind the run does not take it.
#[tokio::test]
async fn a_place_that_comes_free_while_no_warm_runner_can_go_is_the_runs() -> Result<()> {
    let (fleet, gone) = no_warm_runner_can_go().await?;
    let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
    let placement = placement_of(database, &gone).await?;
    // The answer comes after two seconds; the change is made well before.
    answers_wait_for(setup, Some(2));
    let change = async {
        while asked(setup) == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let now = now_millis();
        sql(
            database,
            &format!(
                "UPDATE workload_placements SET state='cleaned',local_absence_proven_at={now},delayed_starts_excluded_at={now} WHERE id='{placement}';
                 UPDATE capacity_allocations SET state='released',released_at={now} WHERE placement_id='{placement}'"
            ),
        )
        .await
    };
    let (passed, changed) =
        tokio::time::timeout(PASS_LIMIT, async { tokio::join!(fleet.pass(), change) }).await?;
    passed?;
    changed?;
    answers_wait_for(setup, None);
    assert_eq!(asked(setup), 1, "the setup: GitHub was asked");
    assert_eq!(
        taken(database).await?,
        [None, None],
        "the plain start took the run's place"
    );
    fleet.pass().await?;
    assert_eq!(placed(database, 100).await?, 1, "the run has no runner");
    fleet.finish().await
}

/// Nor does one asked for in an earlier pass take the next place that comes free.
#[tokio::test]
async fn nor_is_a_plain_runner_asked_for_that_would_take_the_next_place() -> Result<()> {
    let (fleet, gone) = no_warm_runner_can_go().await?;
    let database = &fleet.setup.app.database;
    fleet.pass().await?;
    let requests = plain_requests(database).await?;
    // Between two passes the machine proves the stuck runner gone after all.
    fleet.cleaned(placement_of(database, &gone).await?).await?;
    for _ in 0..2 {
        fleet.pass().await?;
    }
    assert_eq!(
        (requests, placed(database, 100).await?),
        (0, 1),
        "(plain requests while the run waits, its runners placed)"
    );
    fleet.finish().await
}
