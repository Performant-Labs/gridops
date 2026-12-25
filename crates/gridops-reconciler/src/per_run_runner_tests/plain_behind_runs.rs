//! Plain start requests behind a run that waits for a machine (#409). A pool
//! asks a platform for one of its runs at a time, so a run may be told to wait
//! while a machine has room for several. A plain request recorded meanwhile, for
//! a job with a later turn, would get the room the run waits for: two places
//! that come free before the next pass go to the two requests that wait.
//!
//! Whole reconciler passes on the real database file, on the fleet machines of
//! the parent module.

use super::blocked_starts::{
    SECOND_HOST, add_platform, heard, job_on, last_heard, number, rows_in_service, warm_fleet,
    written,
};
use super::place_kept::{placed, placement_of, plain_requests};
use super::silent_machines::another_run;
use super::*;

/// `pool-gh` on a machine that prepares `prepares` runners at a time, with
/// `queue` (SQL) waiting.
pub(super) async fn machine(prepares: i64, queue: &str) -> Result<Fleet> {
    let fleet = Fleet::github_autoscaling(&format!(
        "{REPOSITORIES} UPDATE fleet_hosts SET max_pending_prepares={prepares}; {queue}"
    ))
    .await?;
    switch(&fleet.setup.app.database, true).await?;
    Ok(fleet)
}

/// Run 200 with a plain job for each of `minutes` it has waited.
pub(super) fn plain_jobs(minutes: &[i64]) -> String {
    let jobs = (2000..)
        .zip(minutes)
        .map(|(id, minutes)| job(id, 200, *minutes, LABEL))
        .collect::<String>();
    format!("{}{jobs}", run(200, "pull_request", "topic"))
}

/// The run of each runner `pool-gh` still has, in the order they were asked for;
/// `None` for a plain one.
pub(super) async fn asked_for(database: &SqlitePool) -> Result<Vec<Option<i64>>> {
    Ok(sqlx::query_scalar(
        "SELECT target_run_id FROM runners WHERE pool_id='pool-gh' AND deleted_at IS NULL
            AND status IN ('starting','online','idle') ORDER BY rowid",
    )
    .fetch_all(database)
    .await?)
}

/// The same for the runners a machine has taken, in the order it took them.
pub(super) async fn taken(database: &SqlitePool) -> Result<Vec<Option<i64>>> {
    Ok(sqlx::query_scalar(
        "SELECT r.target_run_id FROM workload_placements p JOIN runners r ON r.id=p.workload_id
          WHERE r.pool_id='pool-gh' ORDER BY p.rowid",
    )
    .fetch_all(database)
    .await?)
}

/// The machine does everything it was asked to, so that all it prepared starts
/// and as many places to prepare come free at once.
async fn answers(fleet: &Fleet) -> Result<()> {
    let asked: Vec<(String, String)> = sqlx::query_as(
        "SELECT placement_id,kind FROM host_commands WHERE state IN ('pending','delivered')
            AND kind IN ('prepare_environment','start_runner') ORDER BY cursor",
    )
    .fetch_all(&fleet.setup.app.database)
    .await?;
    for (placement, kind) in asked {
        let placement = placement.parse()?;
        if kind == "start_runner" {
            fleet.started(placement).await?;
        } else {
            fleet.prepared(placement).await?;
        }
    }
    Ok(())
}

/// Passes until every waiting job has its runner.
pub(super) async fn serve(fleet: &Fleet) -> Result<()> {
    for _ in 0..6 {
        answers(fleet).await?;
        fleet.pass().await?;
    }
    Ok(())
}

/// The first run has one job more than the machine prepares at a time, so the
/// second run waits behind its last request. The younger plain job is not asked
/// for before that run, and gets its runner after it.
#[tokio::test]
async fn a_younger_plain_job_is_not_asked_for_while_a_run_waits_for_the_platform() -> Result<()> {
    let mut wrong = Vec::new();
    for prepares in [1, 2] {
        let fleet = machine(
            prepares,
            &format!(
                "{}{}{}",
                waiting_run(100, prepares + 1, 8),
                waiting_run(101, 1, 6),
                plain_jobs(&[3])
            ),
        )
        .await?;
        let database = &fleet.setup.app.database;
        let first = vec![Some(100); usize::try_from(prepares + 1)?];
        fleet.pass().await?;
        let asked = asked_for(database).await?;
        if asked != first {
            wrong.push(format!("{prepares} at a time: asked for {asked:?}"));
        }
        serve(&fleet).await?;
        let order = taken(database).await?;
        if order != [first, vec![Some(101), None]].concat() {
            wrong.push(format!("{prepares} at a time: served {order:?}"));
        }
        fleet.finish().await?;
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    Ok(())
}

/// The plain runners of the pool's minimum come after every waiting job, so none
/// is asked for before the run that waits.
#[tokio::test]
async fn nor_is_one_for_the_pools_minimum() -> Result<()> {
    let fleet = machine(
        2,
        &format!(
            "UPDATE runner_pools SET min_count=1,desired_count=1 WHERE id='pool-gh';{}{}",
            waiting_run(100, 3, 8),
            waiting_run(101, 1, 6)
        ),
    )
    .await?;
    let database = &fleet.setup.app.database;
    fleet.pass().await?;
    assert_eq!(asked_for(database).await?, [Some(100); 3]);
    serve(&fleet).await?;
    assert_eq!(
        taken(database).await?,
        [Some(100), Some(100), Some(100), Some(101), None]
    );
    fleet.finish().await
}

/// A plain job older than the run that waits keeps its turn: it is asked for in
/// the same pass and served before that run.
#[tokio::test]
async fn a_plain_job_older_than_the_waiting_run_goes_first() -> Result<()> {
    let fleet = machine(
        1,
        &format!(
            "{}{}{}",
            waiting_run(100, 2, 8),
            plain_jobs(&[7]),
            waiting_run(101, 1, 6)
        ),
    )
    .await?;
    let database = &fleet.setup.app.database;
    fleet.pass().await?;
    assert_eq!(asked_for(database).await?, [Some(100), Some(100), None]);
    serve(&fleet).await?;
    assert_eq!(
        taken(database).await?,
        [Some(100), Some(100), None, Some(101)]
    );
    fleet.finish().await
}

/// Both runs need x64. The plain job for the pool's other platform starts at
/// once, the one for theirs waits.
#[tokio::test]
async fn a_platform_the_waiting_run_does_not_need_is_not_held_back() -> Result<()> {
    let fleet = machine(
        1,
        &format!(
            "{}{}{}{}{}{}{}{}",
            run(100, "pull_request", "topic"),
            job_on(1000, 100, 8, "x64"),
            job_on(1001, 100, 8, "x64"),
            run(101, "pull_request", "topic"),
            job_on(1010, 101, 6, "x64"),
            run(200, "pull_request", "topic"),
            job(2000, 200, 3, &format!("{LABEL}\",\"x64")),
            job(2001, 200, 2, &format!("{LABEL}\",\"arm64")),
        ),
    )
    .await?;
    let database = &fleet.setup.app.database;
    add_platform(database, false, 8000).await?;
    fleet.pass().await?;
    let plain: Vec<(String, bool)> = sqlx::query_as(
        "SELECT architecture,EXISTS (SELECT 1 FROM workload_placements p WHERE p.workload_id=r.id)
           FROM runners r WHERE pool_id='pool-gh' AND target_run_id IS NULL ORDER BY rowid",
    )
    .fetch_all(database)
    .await?;
    assert_eq!(
        plain,
        [("ARM64".to_owned(), true)],
        "plain runners asked for (architecture, on a machine)"
    );
    fleet.finish().await
}

/// No machine of the platform can take the runs now, for whatever reason. A plain
/// request behind them would only be the first one taken when a machine is back,
/// so none is made. Without the runs it is, as ever.
#[tokio::test]
async fn no_plain_job_is_asked_for_behind_a_run_on_a_platform_no_machine_can_serve_now()
-> Result<()> {
    let mut wrong = Vec::new();
    for state in ["silent", "paused", "draining"] {
        for runs_wait in [false, true] {
            let runs = format!("{}{}", waiting_run(100, 2, 8), waiting_run(101, 1, 6));
            let queue = plain_jobs(&[3]);
            let fleet = machine(
                1,
                &if runs_wait {
                    format!("{runs}{queue}")
                } else {
                    queue
                },
            )
            .await?;
            let database = &fleet.setup.app.database;
            for _ in 0..2 {
                if state == "silent" {
                    last_heard(database, HOST, 11).await?;
                } else {
                    sql(
                        database,
                        &format!(
                            "UPDATE fleet_hosts SET lifecycle_state='{state}',authority_expires_at=NULL"
                        ),
                    )
                    .await?;
                }
                pass(&fleet.setup).await?;
            }
            let asked = asked_for(database).await?;
            if asked != vec![None; usize::from(!runs_wait)] {
                wrong.push(format!("{state}, runs wait: {runs_wait}: {asked:?}"));
            }
            fleet.finish().await?;
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    Ok(())
}

/// A pass while the first machine was last heard a minute ago: it takes no work.
async fn away(fleet: &Fleet) -> Result<()> {
    last_heard(&fleet.setup.app.database, HOST, 1).await?;
    pass(&fleet.setup).await
}

/// How many runners the machines have room for.
async fn room(database: &SqlitePool, runners: i64) -> Result<()> {
    sql(
        database,
        &format!("UPDATE host_resource_domains SET cpu_millis={runners}000"),
    )
    .await
}

/// The pool's only machine is away for a while, with a run and younger plain jobs
/// waiting for it, and the pool's minimum. The run's request is withdrawn, and so
/// are theirs; none is made or withdrawn again until the machine is back. Then
/// the run is the first it takes, however many it prepares at once.
#[tokio::test]
async fn when_the_machine_is_back_the_run_goes_before_the_plain_jobs_behind_it() -> Result<()> {
    let mut wrong = Vec::new();
    for (prepares, kept) in [(1, 0), (3, 0), (3, 2)] {
        let what = format!("{prepares} at a time, minimum {kept}");
        let fleet = machine(
            prepares,
            &format!(
                "UPDATE runner_pools SET min_count={kept},desired_count={kept} WHERE id='pool-gh';{}{}",
                waiting_run(100, 1, 8),
                plain_jobs(&[3, 2, 1])
            ),
        )
        .await?;
        let database = &fleet.setup.app.database;
        room(database, 0).await?;
        fleet.pass().await?;
        assert_eq!(asked_for(database).await?, [Some(100), None], "the setup");
        away(&fleet).await?;
        let asked = asked_for(database).await?;
        if !asked.is_empty() {
            wrong.push(format!("{what}: asked for while away: {asked:?}"));
        }
        // The next pass deletes the rows that were withdrawn.
        away(&fleet).await?;
        let first = written(database).await?;
        for round in 1..=3 {
            away(&fleet).await?;
            let now = written(database).await?;
            if now != first {
                wrong.push(format!(
                    "{what}, pass {round}: [events, audits, runners, requests] {first:?} is {now:?}"
                ));
            }
        }
        room(database, 8).await?;
        fleet.pass().await?;
        let order = taken(database).await?;
        if order.first() != Some(&Some(100)) {
            wrong.push(format!("{what}: taken when back: {order:?}"));
        }
        fleet.finish().await?;
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    Ok(())
}

/// The machine was away for long and three plain jobs wait for it, for a label only
/// this pool has. No run waits any more when it comes back: there never was one,
/// it was cancelled, or another pool served it. In the first pass with the machine
/// the jobs have their requests and it takes as many as it prepares at once, so
/// the pool doesn't stay empty.
#[tokio::test]
async fn without_a_waiting_run_the_plain_jobs_start_as_soon_as_the_machine_is_back() -> Result<()> {
    let mut wrong = Vec::new();
    for case in ["no run", "the run was cancelled", "another pool served it"] {
        let plain = (2000..)
            .zip([3, 2, 1])
            .map(|(id, minutes)| job(id, 200, minutes, "shared"))
            .collect::<String>();
        let run = if case == "no run" {
            String::new()
        } else {
            waiting_run(100, 1, 8)
        };
        let fleet = machine(
            2,
            &format!("{}{plain}{run}", super::run(200, "pull_request", "topic")),
        )
        .await?;
        let database = &fleet.setup.app.database;
        room(database, 0).await?;
        // The age of a request counts from its operation, whose time is fixed.
        sql(database, "DROP TRIGGER fleet_operations_immutable_request").await?;
        fleet.pass().await?;
        if case == "another pool served it" {
            sql(
                database,
                &format!(
                    "{} UPDATE runner_pools SET labels='[\"{LABEL}\"]' WHERE id='ci'",
                    pool("ci", 5, 99)
                ),
            )
            .await?;
        }
        for round in 1..=4 {
            last_heard(database, HOST, 11).await?;
            // Requests from before are given up after ten minutes.
            sql(
                database,
                "UPDATE workload_intents SET created_at=created_at-660000 WHERE status='queued';
                 UPDATE fleet_operations SET created_at=created_at-660000
                  WHERE id IN (SELECT id FROM workload_intents WHERE status='queued')",
            )
            .await?;
            let old = asked_for(database).await?.len();
            pass(&fleet.setup).await?;
            let given_up: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM workload_intents WHERE status='cancelled'",
            )
            .fetch_one(database)
            .await?;
            assert!(
                old == 0 || given_up > 0,
                "the setup: an old request is given up"
            );
            if case == "the run was cancelled" && round == 4 {
                assert!(
                    asked_for(database).await?.is_empty(),
                    "the setup: held back"
                );
                cancel(database, 1000).await?;
            }
        }
        if case == "another pool served it" {
            assert_eq!(
                rows_in_service(database, "ci", Some(100)).await?,
                1,
                "the setup"
            );
        }
        room(database, 8).await?;
        fleet.pass().await?;
        let (asked, taken) = (asked_for(database).await?, taken(database).await?);
        if (asked.as_slice(), taken.as_slice()) != (&[None; 3][..], &[None; 2][..]) {
            wrong.push(format!("{case}: asked for {asked:?}, taken {taken:?}"));
        }
        fleet.finish().await?;
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    Ok(())
}

/// The machine comes back for one pass only, over and over, and has room the
/// second time: the run has its runner then, not the plain jobs behind it.
#[tokio::test]
async fn an_outage_that_repeats_does_not_keep_the_run_from_its_runner() -> Result<()> {
    let mut wrong = Vec::new();
    for prepares in [1, 3] {
        let fleet = machine(
            prepares,
            &format!("{}{}", waiting_run(100, 1, 8), plain_jobs(&[5, 4, 3, 2, 1])),
        )
        .await?;
        let database = &fleet.setup.app.database;
        room(database, 0).await?;
        fleet.pass().await?;
        for back in 1..=3 {
            for _ in 0..2 {
                away(&fleet).await?;
            }
            if back == 2 {
                room(database, 8).await?;
            }
            fleet.pass().await?;
            let order = taken(database).await?;
            if back >= 2 && order.first() != Some(&Some(100)) {
                wrong.push(format!("{prepares} at a time, back {back}: {order:?}"));
            }
        }
        fleet.finish().await?;
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    Ok(())
}

/// When the machine goes away the one request is an older run's, and the second
/// run never had one. It still goes before the plain job.
#[tokio::test]
async fn a_run_that_had_no_request_of_its_own_keeps_its_turn_through_an_outage() -> Result<()> {
    let fleet = machine(
        3,
        &format!(
            "{}{}{}",
            waiting_run(101, 1, 8),
            waiting_run(100, 1, 6),
            plain_jobs(&[3, 2])
        ),
    )
    .await?;
    let database = &fleet.setup.app.database;
    room(database, 0).await?;
    fleet.pass().await?;
    assert_eq!(asked_for(database).await?, [Some(101)], "the setup");
    for _ in 0..3 {
        away(&fleet).await?;
    }
    assert!(asked_for(database).await?.is_empty());
    room(database, 8).await?;
    serve(&fleet).await?;
    assert_eq!(taken(database).await?, [Some(101), Some(100), None, None]);
    fleet.finish().await
}

/// The request of a plain job older than the run waits through the outage, the
/// same one all along, and is the first the machine takes.
#[tokio::test]
async fn an_older_plain_job_keeps_its_request_through_an_outage() -> Result<()> {
    let fleet = machine(
        3,
        &format!("{}{}", plain_jobs(&[8, 3]), waiting_run(100, 1, 6)),
    )
    .await?;
    let database = &fleet.setup.app.database;
    let waiting = "SELECT group_concat(rowid) FROM workload_intents WHERE status='queued'";
    room(database, 0).await?;
    fleet.pass().await?;
    assert_eq!(asked_for(database).await?, [None], "the setup");
    let request: String = sqlx::query_scalar(waiting).fetch_one(database).await?;
    for _ in 0..3 {
        away(&fleet).await?;
        let now: String = sqlx::query_scalar(waiting).fetch_one(database).await?;
        assert_eq!(now, request);
    }
    room(database, 8).await?;
    serve(&fleet).await?;
    assert_eq!(taken(database).await?, [None, Some(100), None]);
    fleet.finish().await
}

/// The machine of the platform the run needs is away. The plain job for the
/// pool's other platform starts on its machine, the one for the run's waits.
#[tokio::test]
async fn an_outage_holds_back_only_the_platform_the_run_needs() -> Result<()> {
    let fleet = machine(
        1,
        &format!(
            "{}{}{}{}{}",
            run(100, "pull_request", "topic"),
            job_on(1000, 100, 8, "x64"),
            run(200, "pull_request", "topic"),
            job(2000, 200, 3, &format!("{LABEL}\",\"x64")),
            job(2001, 200, 2, &format!("{LABEL}\",\"arm64")),
        ),
    )
    .await?;
    let database = &fleet.setup.app.database;
    add_platform(database, false, 8000).await?;
    for _ in 0..2 {
        heard(database, SECOND_HOST).await?;
        away(&fleet).await?;
    }
    let plain: Vec<(String, bool)> = sqlx::query_as(
        "SELECT architecture,EXISTS (SELECT 1 FROM workload_placements p WHERE p.workload_id=r.id)
           FROM runners r WHERE pool_id='pool-gh' ORDER BY rowid",
    )
    .fetch_all(database)
    .await?;
    assert_eq!(
        plain,
        [("ARM64".to_owned(), true)],
        "runners asked for (architecture, on a machine)"
    );
    fleet.finish().await
}

/// While its machine is away the pool is not even the one that counts the run's
/// job: the first pool for the label is full, and keeps it. The plain job, for a
/// label only this pool has, still waits for its turn.
#[tokio::test]
async fn a_run_that_another_pool_counts_during_the_outage_keeps_its_turn_here() -> Result<()> {
    let plain = format!(
        "{}{}",
        run(200, "pull_request", "topic"),
        job(2000, 200, 3, "shared")
    );
    let fleet = machine(
        1,
        &format!(
            "{}{plain}{} UPDATE runner_pools SET labels='[\"{LABEL}\"]' WHERE id='ci';
             INSERT INTO runners (id,pool_id,name,status,busy,created_at,updated_at)
               VALUES ('taken','ci','taken','busy',1,unixepoch()*1000,unixepoch()*1000);",
            waiting_run(100, 1, 8),
            pool("ci", 1, 5)
        ),
    )
    .await?;
    let database = &fleet.setup.app.database;
    room(database, 0).await?;
    fleet.pass().await?;
    assert_eq!(asked_for(database).await?, [Some(100), None], "the setup");
    away(&fleet).await?;
    let owner = gridops_core::queued_job_ownership(database)
        .await?
        .into_iter()
        .find(|owner| owner.job_id == 1000)
        .context("the run's job has a pool")?;
    assert_eq!(owner.pool_id, "ci", "the setup");
    away(&fleet).await?;
    assert!(
        asked_for(database).await?.is_empty(),
        "plain requests wait during the outage"
    );
    room(database, 8).await?;
    fleet.pass().await?;
    assert_eq!(taken(database).await?, [Some(100)]);
    fleet.finish().await
}

/// Both places of a full pool are on their way back, and the run needs one. A
/// machine that proves only the first runner gone gives that place to the run:
/// no plain request waits there to take it before the next pass. It makes no
/// difference whether the plain job was asked for before the run arrived.
#[tokio::test]
async fn the_first_place_that_comes_free_in_a_full_pool_is_the_runs() -> Result<()> {
    let mut wrong = Vec::new();
    for asked_before in [false, true] {
        let (fleet, runners) = warm_fleet(2, 2, 2).await?;
        let database = &fleet.setup.app.database;
        switch(database, true).await?;
        sql(
            database,
            &format!(
                "UPDATE runner_pools SET min_count=0,desired_count=0 WHERE id='pool-gh';
                 UPDATE runners SET status='failed',updated_at={};{}",
                now_millis(),
                plain_jobs(&[1])
            ),
        )
        .await?;
        if asked_before {
            fleet.pass().await?;
            assert_eq!(plain_requests(database).await?, 1, "the setup");
        }
        another_run(database, 100, 5).await?;
        fleet.pass().await?;
        let requests = plain_requests(database).await?;
        fleet
            .cleaned(placement_of(database, &runners[0]).await?)
            .await?;
        fleet.pass().await?;
        fleet.pass().await?;
        let served = (
            requests,
            placed(database, 100).await?,
            taken(database).await?.len(),
        );
        if served != (0, 1, 3) {
            wrong.push(format!(
                "asked for before: {asked_before}: (plain requests while the run waits, its runners placed, placements) is {served:?}"
            ));
        }
        fleet.finish().await?;
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    Ok(())
}

/// The same between two runs. The younger one's request waits for a full machine
/// when the older run arrives, and the pool's one place, its maximum lowered
/// meanwhile, is on its way back. It is the older run's when it is free.
#[tokio::test]
async fn nor_does_a_younger_runs_request_take_that_place() -> Result<()> {
    let (fleet, runners) = warm_fleet(1, 2, 1).await?;
    let database = &fleet.setup.app.database;
    switch(database, true).await?;
    sql(
        database,
        "UPDATE runner_pools SET min_count=0,desired_count=0 WHERE id='pool-gh';
         UPDATE host_resource_domains SET cpu_millis=1000;
         UPDATE runners SET status='busy',busy=1",
    )
    .await?;
    another_run(database, 101, 2).await?;
    fleet.pass().await?;
    assert_eq!(
        (asked_for(database).await?, placed(database, 101).await?),
        (vec![Some(101)], 0),
        "the setup: its request waits"
    );
    sql(
        database,
        &format!(
            "UPDATE runner_pools SET max_count=1 WHERE id='pool-gh';
             UPDATE runners SET status='failed',busy=0,updated_at={} WHERE id='{}'",
            now_millis(),
            runners[0]
        ),
    )
    .await?;
    another_run(database, 100, 5).await?;
    fleet.pass().await?;
    fleet
        .cleaned(placement_of(database, &runners[0]).await?)
        .await?;
    for _ in 0..2 {
        fleet.pass().await?;
    }
    assert_eq!(
        (placed(database, 100).await?, placed(database, 101).await?),
        (1, 0),
        "runners placed (the older run, the younger)"
    );
    fleet.finish().await
}

/// Three plain requests wait for a full machine when a run arrives that is older
/// than two of their jobs. Those two are withdrawn at once, though the run can't
/// ask yet, and nothing more is written while it waits. When two places come
/// free the run has the second.
#[tokio::test]
async fn plain_requests_left_from_an_earlier_pass_give_way_to_a_run_that_has_to_wait() -> Result<()>
{
    let fleet = machine(2, &plain_jobs(&[8, 3, 2])).await?;
    let database = &fleet.setup.app.database;
    sql(database, "UPDATE host_resource_domains SET cpu_millis=0").await?;
    fleet.pass().await?;
    assert_eq!(plain_requests(database).await?, 3, "the setup");
    another_run(database, 100, 6).await?;
    fleet.pass().await?;
    assert_eq!(
        asked_for(database).await?,
        [None],
        "the older job's request alone stays"
    );
    // The next pass deletes the rows of the two that were withdrawn.
    fleet.pass().await?;
    let first = written(database).await?;
    for round in 1..=3 {
        fleet.pass().await?;
        assert_eq!(
            written(database).await?,
            first,
            "pass {round}: [events, audits, runners, requests]"
        );
    }
    sql(database, "UPDATE host_resource_domains SET cpu_millis=8000").await?;
    serve(&fleet).await?;
    assert_eq!(taken(database).await?, [None, Some(100), None, None]);
    fleet.finish().await
}

/// A machine takes the first run's request in the middle of a pass, after the
/// second run was told to wait for it. Neither the third run nor the plain job
/// is asked for before the second run then.
#[tokio::test]
async fn a_request_taken_during_a_pass_lets_no_later_job_ask_before_the_run_told_to_wait()
-> Result<()> {
    let fleet = machine(
        1,
        &format!("{}{}", waiting_run(100, 1, 8), plain_jobs(&[2])),
    )
    .await?;
    let database = &fleet.setup.app.database;
    sql(database, "UPDATE host_resource_domains SET cpu_millis=0").await?;
    fleet.pass().await?;
    assert_eq!(asked_for(database).await?, [Some(100), None], "the setup");
    // Run 101 makes the plain request give way, and that is the moment.
    sql(
        database,
        &format!(
            "CREATE TRIGGER taken AFTER UPDATE OF status ON workload_intents WHEN NEW.status='cancelled'
               BEGIN UPDATE workload_intents SET status='admitted'
                      WHERE workload_id IN (SELECT id FROM runners WHERE target_run_id=100); END;
             {}{}",
            waiting_run(101, 1, 6),
            waiting_run(102, 1, 4)
        ),
    )
    .await?;
    fleet.pass().await?;
    assert_eq!(
        number(
            database,
            "SELECT COUNT(*) FROM workload_intents WHERE status='admitted'"
        )
        .await?,
        1,
        "the setup: the first run's request was taken"
    );
    assert_eq!(asked_for(database).await?, [Some(100)]);
    fleet.pass().await?;
    assert_eq!(
        asked_for(database).await?.get(..2),
        Some([Some(100), Some(101)].as_slice()),
        "the next pass"
    );
    fleet.finish().await
}

/// Two reconcilers pass at once, over and over: the plain job is still served
/// last.
#[tokio::test]
async fn two_reconcilers_at_once_let_no_younger_plain_job_overtake_a_run() -> Result<()> {
    let fleet = machine(
        2,
        &format!(
            "{}{}{}",
            waiting_run(100, 3, 8),
            waiting_run(101, 1, 6),
            plain_jobs(&[3])
        ),
    )
    .await?;
    let database = &fleet.setup.app.database;
    let other = fleet.setup.second_reconciler().await?;
    for _ in 0..7 {
        fleet.fresh().await?;
        tokio::time::timeout(PASS_LIMIT * 2, async {
            tokio::join!(run_pass(&fleet.setup.app), run_pass(&other))
        })
        .await?;
        answers(&fleet).await?;
    }
    let order = taken(database).await?;
    assert_eq!(order.len(), 5, "{order:?}");
    assert_eq!(order.last(), Some(&None), "{order:?}");
    other.database.close().await;
    fleet.finish().await
}
