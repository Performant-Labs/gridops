//! One place costs one runner (#409). Once an idle runner of a machine has been
//! given up for a waiting request, its place is on its way back for that request
//! until the machine proves it gone. No other runner goes for it meanwhile, in
//! that pass or a later one, whatever kind of request it is, whether a run waits or
//! not (#437).
//!
//! Whole reconciler passes on the real database file, in a pool on fleet
//! machines. The machines prove nothing gone unless a test says so.

use super::blocked_starts::{number, removed};
use super::queued_jobs::{BOTH, Full, full, left};
use super::silent_machines::another_run;
use super::*;
use crate::idle_eviction_tests::a_job_of_another_pool_waits;

/// How many of `runners` are left after each of `passes`, two minutes apart.
async fn left_after_each(fleet: &Fleet, runners: &[String], passes: usize) -> Result<Vec<usize>> {
    let mut counts = Vec::new();
    for _ in 0..passes {
        fleet.pass().await?;
        counts.push(left(&fleet.setup.app.database, runners).await?.len());
        the_clock_moves(2).await;
    }
    Ok(counts)
}

/// Three warm runners, the pool's minimum, fill its only machine, and a run waits.
/// One goes for the run. The pool is then short of its minimum and asks for a
/// plain runner too, which waits for the same machine. That request costs no
/// other warm runner while the first one's place is on its way back.
#[tokio::test]
async fn the_request_for_the_minimum_costs_no_second_runner_while_a_run_waits() -> Result<()> {
    let (fleet, runners) = full(Full::Machine, 3).await?;
    let database = &fleet.setup.app.database;
    seen_listening(&fleet.setup).await?;
    another_run(database, 100, 1).await?;
    let counts = left_after_each(&fleet, &runners, 5).await?;
    assert_eq!(
        number(
            database,
            "SELECT COUNT(*) FROM workload_intents i JOIN runners r ON r.id=i.workload_id
              WHERE i.status='queued' AND r.target_run_id IS NULL AND r.deleted_at IS NULL"
        )
        .await?,
        1,
        "the setup: a request for the minimum waits"
    );
    assert_eq!(counts, [2; 5], "warm runners left after each pass");
    fleet.finish().await
}

/// A full machine with `warm` warm runners of a pool that wants one more, whose
/// request waits, and `jobs` jobs of another pool that those runners can't take, each with its
/// request. No run waits. The runners have listened for long enough.
async fn jobs_of_another_pool(warm: usize, jobs: i64) -> Result<(Fleet, Vec<String>)> {
    let (fleet, runners) = full(Full::Machine, warm).await?;
    let database = &fleet.setup.app.database;
    sql(
        database,
        "UPDATE runner_pools SET min_count=min_count+1,desired_count=desired_count+1 WHERE id='pool-gh'",
    )
    .await?;
    a_job_of_another_pool_waits(database).await?;
    for job in 1..jobs {
        sql(
            database,
            &format!(
                "INSERT INTO workflow_jobs (id,run_id,name,status,labels,html_url,created_at,updated_at)
                   SELECT id+{job},run_id,name,status,labels,html_url,created_at,updated_at FROM workflow_jobs WHERE id=9000"
            ),
        )
        .await?;
    }
    github_shows(&fleet.setup, "online", false).await?;
    fleet.pass().await?;
    assert_eq!(
        left(database, &runners).await?.len(),
        warm,
        "the setup: no runner has listened for long enough yet"
    );
    assert_eq!(
        number(
            database,
            "SELECT COUNT(*) FROM workload_intents WHERE pool_id='pool-two' AND status='queued'"
        )
        .await?,
        jobs,
        "the setup: a request for each job"
    );
    // The request for the pool's own minimum comes after those of the jobs.
    sql(
        database,
        "UPDATE workload_intents SET created_at=created_at+60000 WHERE pool_id='pool-gh' AND status='queued'",
    )
    .await?;
    seen_listening(&fleet.setup).await?;
    Ok((fleet, runners))
}

/// The machine proves gone what it was asked to clean up.
async fn places_come_free(fleet: &Fleet) -> Result<()> {
    let asked: Vec<String> = sqlx::query_scalar(
        "SELECT placement_id FROM host_commands WHERE kind='cleanup' AND state='pending'",
    )
    .fetch_all(&fleet.setup.app.database)
    .await?;
    anyhow::ensure!(!asked.is_empty(), "no cleanup was asked for");
    for placement in asked {
        fleet.cleaned(placement.parse()?).await?;
    }
    Ok(())
}

/// The same with no run waiting, but jobs of another pool that the warm runners
/// cannot take: each costs one of them, and no more while its room is on its way
/// (#437). Before, one went in each pass. The request for the minimum alone, with no
/// job behind it, costs none (`warm_runner`, #405).
#[tokio::test]
async fn without_a_run_each_waiting_job_costs_one_warm_runner() -> Result<()> {
    // The pools take turns: of three places the second goes to the request for the minimum
    // of the warm runners' own pool, and the third to the second job.
    for (jobs, expected) in [(1, [3, 3, 3, 3]), (2, [3, 2, 1, 1])] {
        let (fleet, runners) = jobs_of_another_pool(4, jobs).await?;
        // At most two minutes apart, so within the time a place may take.
        fleet.pass().await?;
        let mut counts = vec![left(&fleet.setup.app.database, &runners).await?.len()];
        for _ in 1..4 {
            the_clock_moves(1).await;
            fleet.pass().await?;
            counts.push(left(&fleet.setup.app.database, &runners).await?.len());
        }
        assert_eq!(
            counts, expected,
            "{jobs} jobs: warm runners after each pass"
        );
        fleet.finish().await?;
    }
    Ok(())
}

/// The request for the pool's minimum is older than the job's, so admission gives it the
/// first place. The job doesn't wait for a place that goes to another: it costs a second
/// runner, and not a third.
#[tokio::test]
async fn a_job_behind_an_older_request_gets_a_place_of_its_own() -> Result<()> {
    let (fleet, runners) = jobs_of_another_pool(3, 1).await?;
    let database = &fleet.setup.app.database;
    sql(
        database,
        "UPDATE workload_intents SET created_at=created_at-120000 WHERE pool_id='pool-gh' AND status='queued'",
    )
    .await?;
    let mut counts = Vec::new();
    for _ in 0..4 {
        fleet.pass().await?;
        counts.push(left(database, &runners).await?.len());
        the_clock_moves(1).await;
    }
    assert_eq!(counts, [2, 1, 1, 1], "warm runners after each pass");
    fleet.finish().await
}

/// A run of the warm runners' own pool waits behind an older job of another pool. The
/// first place is that job's, so the run has none coming, though the place that comes
/// back is one of the run's pool. It has none either while a runner of the pool has just
/// finished on another machine, which can't take the run. Asked about one runner: whether
/// it is asked about at all takes another request of the pool with no place coming.
#[tokio::test]
async fn a_run_behind_an_older_job_does_not_wait_for_that_jobs_place() -> Result<()> {
    for finished_elsewhere in [false, true] {
        let (mut fleet, runners) = jobs_of_another_pool(3, 1).await?;
        sql(
            &fleet.setup.app.database,
            "UPDATE workload_intents SET created_at=created_at-600000 WHERE pool_id='pool-two' AND status='queued'",
        )
        .await?;
        another_run(&fleet.setup.app.database, 100, 1).await?;
        fleet.pass().await?;
        if finished_elsewhere {
            let second = fleet.add_machine(1, 1000).await?;
            finished_on(&fleet.setup.app.database, &second.to_string(), &runners[0]).await?;
        }
        let app = &fleet.setup.app;
        let database = &app.database;
        assert_eq!(left(database, &runners).await?.len(), 2, "the setup");
        assert_eq!(noted(app).len(), 1, "the setup: it went for a waiting job");
        let coming_back: i64 = sqlx::query_scalar(crate::PLACES_COMING_BACK)
            .bind("pool-gh")
            .bind(app.sightings.given_up.snapshot().runners()?)
            .fetch_one(database)
            .await?;
        assert_eq!(coming_back, i64::from(finished_elsewhere), "the setup");
        let stays = left(database, &runners).await?[0];
        let wanted = crate::wanted_place(
            app,
            "pool-gh",
            &runners[stays],
            true,
            &mut crate::JobsRequests::new(),
        )
        .await?;
        assert!(
            wanted.is_some(),
            "the run waits for the older job's place; a runner finished elsewhere: {finished_elsewhere}"
        );
        fleet.finish().await?;
    }
    Ok(())
}

/// A runner like `like` has finished on `machine`, which hasn't proved it gone and takes no
/// new ones.
async fn finished_on(database: &SqlitePool, machine: &str, like: &str) -> Result<()> {
    sql(
        database,
        &format!(
            "UPDATE host_backends SET enabled=0 WHERE host_id='{machine}';
             CREATE TEMP TABLE op AS SELECT * FROM fleet_operations
               WHERE id=(SELECT intent_id FROM workload_placements WHERE workload_id='{like}');
             CREATE TEMP TABLE asked AS SELECT * FROM workload_intents WHERE id=(SELECT id FROM op);
             CREATE TEMP TABLE placed AS SELECT * FROM workload_placements WHERE workload_id='{like}';
             UPDATE op SET id='elsewhere',idempotency_key='elsewhere';
             UPDATE asked SET id='elsewhere',workload_id='finished';
             UPDATE placed SET id='elsewhere',intent_id='elsewhere',workload_id='finished',runner_id=NULL,host_id='{machine}',
               local_absence_proven_at=NULL,delayed_starts_excluded_at=NULL,
               host_epoch=(SELECT epoch FROM fleet_hosts WHERE id='{machine}'),
               backend_id=(SELECT id FROM host_backends WHERE host_id='{machine}' LIMIT 1);
             CREATE TEMP TABLE row_of AS SELECT * FROM runners WHERE id='{like}';
             UPDATE row_of SET id='finished',name='finished',github_runner_id=NULL,container_id=NULL,status='deleted',
               updated_at=unixepoch()*1000,deleted_at=unixepoch()*1000;
             INSERT INTO runners SELECT * FROM row_of;
             DROP TABLE row_of;
             INSERT INTO fleet_operations SELECT * FROM op;
             INSERT INTO workload_intents SELECT * FROM asked;
             INSERT INTO workload_placements SELECT * FROM placed;
             DROP TABLE op; DROP TABLE asked; DROP TABLE placed;"
        ),
    )
    .await
}

/// Once the machine has proved the runner gone, the room is the job's: no other
/// runner goes before admission has given it out. If something else takes the room,
/// the job costs the next runner.
#[tokio::test]
async fn a_place_that_came_free_costs_no_second_runner_unless_it_is_taken() -> Result<()> {
    for taken in [false, true] {
        let (fleet, runners) = jobs_of_another_pool(3, 1).await?;
        let database = &fleet.setup.app.database;
        fleet.pass().await?;
        assert_eq!(left(database, &runners).await?.len(), 2, "the setup");
        // The pass that asks the machine to clean up.
        fleet.pass().await?;
        places_come_free(&fleet).await?;
        if taken {
            sql(
                database,
                "UPDATE host_resource_domains SET cpu_millis=cpu_millis-1000",
            )
            .await?;
        }
        let mut counts = Vec::new();
        // Both within the five minutes that a place counts.
        for _ in 0..2 {
            seen_listening(&fleet.setup).await?;
            fleet.pass().await?;
            counts.push(left(database, &runners).await?.len());
        }
        let expected = if taken { [1; 2] } else { [2; 2] };
        assert_eq!(counts, expected, "the room is taken: {taken}");
        fleet.finish().await?;
    }
    Ok(())
}

/// The machines that runners were given up on whose places still count.
fn noted(app: &Reconciler) -> Vec<String> {
    app.sightings.given_up.snapshot().machines()
}

/// A machine that is too small for the job's runner loses none for it.
#[tokio::test]
async fn a_job_too_large_for_the_machine_costs_no_runner_there() -> Result<()> {
    let (fleet, runners) = jobs_of_another_pool(2, 1).await?;
    let database = &fleet.setup.app.database;
    sql(
        database,
        "UPDATE pool_execution_profiles SET cpu_millis=3000 WHERE pool_id='pool-two'",
    )
    .await?;
    for _ in 0..2 {
        fleet.pass().await?;
        the_clock_moves(1).await;
    }
    assert_eq!(left(database, &runners).await?, [0, 1]);
    fleet.finish().await
}

/// What is left on a machine is read from the runners given up, not from all the
/// placements the machine ever had.
#[tokio::test]
async fn the_read_of_what_is_left_walks_no_history() -> Result<()> {
    let (fleet, _) = full(Full::Machine, 1).await?;
    let plan: Vec<String> = sqlx::query(sqlx::AssertSqlSafe(format!(
        "EXPLAIN QUERY PLAN {}",
        crate::given_up::LEFT_ON_THE_MACHINE
    )))
    .fetch_all(&fleet.setup.app.database)
    .await?
    .iter()
    .map(|row| row.get("detail"))
    .collect();
    for index in [
        "(workload_id=?)",
        "capacity_allocations_domain_idx (domain_id=? AND state=?)",
    ] {
        assert!(
            plan.iter().any(|step| step.contains(index)),
            "{index}: {plan:#?}"
        );
    }
    assert!(
        !plan.iter().any(|step| step.contains("SCAN capacity")
            || step.contains("SCAN p")
            || step.contains("workload_placements_host_idx")),
        "{plan:#?}"
    );
    fleet.finish().await
}

/// The place comes free between two steps of a pass, after admission and before a
/// runner is given up. The job costs no other one then: the next pass gives it the
/// room. If something else has it already, the job costs another at once.
#[tokio::test]
async fn a_place_that_comes_free_in_the_middle_of_a_pass_is_the_jobs() -> Result<()> {
    for taken in [false, true] {
        let (fleet, runners) = jobs_of_another_pool(3, 1).await?;
        let app = &fleet.setup.app;
        for _ in 0..2 {
            fleet.pass().await?;
        }
        assert_eq!(left(&app.database, &runners).await?, [1, 2], "the setup");
        places_come_free(&fleet).await?;
        if taken {
            sql(
                &app.database,
                "UPDATE host_resource_domains SET cpu_millis=cpu_millis-1000",
            )
            .await?;
        }
        let wanted = crate::wanted_place(
            app,
            "pool-gh",
            &runners[1],
            false,
            &mut crate::JobsRequests::new(),
        )
        .await?;
        assert_eq!(wanted.is_some(), taken, "the room is taken: {taken}");
        assert_eq!(noted(app).len(), 1, "before admission");
        // GitHub is asked about the same runner once a minute at most.
        the_clock_moves(2).await;
        fleet.pass().await?;
        // A place that was given out counts no longer; that of a second runner does.
        assert_eq!(noted(app).len(), usize::from(taken));
        fleet.finish().await?;
    }
    Ok(())
}

/// The job's pool asks for one runner more after the first warm runner went, and the
/// job now counts for that newer request. It still is one job (#437).
#[tokio::test]
async fn a_newer_request_of_the_jobs_pool_costs_no_second_runner() -> Result<()> {
    let (fleet, runners) = jobs_of_another_pool(3, 1).await?;
    let database = &fleet.setup.app.database;
    fleet.pass().await?;
    let mut counts = vec![left(database, &runners).await?.len()];
    sql(
        database,
        "UPDATE runner_pools SET min_count=2,desired_count=2,max_count=MAX(max_count,2) WHERE id='pool-two'",
    )
    .await?;
    for _ in 1..4 {
        the_clock_moves(1).await;
        fleet.pass().await?;
        counts.push(left(database, &runners).await?.len());
    }
    assert_eq!(
        number(
            database,
            "SELECT COUNT(*) FROM workload_intents WHERE pool_id='pool-two' AND status='queued'"
        )
        .await?,
        2,
        "the setup: a second request"
    );
    assert_eq!(counts, [2; 4], "warm runners after each pass");
    fleet.finish().await
}

/// A job whose runner needs the room of two costs a warm runner in each pass until it
/// fits, as before #437. Were it to stop at two, a smaller request could take each place
/// as it comes back, and the job would wait longer than it did: an hour, after which a
/// machine is held for it (#477).
#[tokio::test]
async fn a_job_that_needs_the_room_of_several_costs_a_runner_in_each_pass() -> Result<()> {
    let (fleet, runners) = jobs_of_another_pool(3, 1).await?;
    let database = &fleet.setup.app.database;
    sql(
        database,
        "UPDATE pool_execution_profiles SET cpu_millis=2000 WHERE pool_id='pool-two'",
    )
    .await?;
    fleet.pass().await?;
    let mut counts = vec![left(database, &runners).await?.len()];
    for _ in 1..4 {
        the_clock_moves(1).await;
        fleet.pass().await?;
        counts.push(left(database, &runners).await?.len());
    }
    assert_eq!(counts, [2, 1, 0, 0], "warm runners after each pass");
    fleet.finish().await
}

/// A place the machine doesn't give back holds the job up for five minutes only.
#[tokio::test]
async fn a_place_that_does_not_come_back_costs_another_runner_after_five_minutes() -> Result<()> {
    let (fleet, runners) = jobs_of_another_pool(3, 1).await?;
    let mut counts = Vec::new();
    for _ in 0..4 {
        fleet.pass().await?;
        counts.push(left(&fleet.setup.app.database, &runners).await?.len());
        the_clock_moves(2).await;
    }
    assert_eq!(counts, [2, 2, 2, 1], "warm runners after each pass");
    fleet.finish().await
}

/// A runner that stays after all, since GitHub doesn't confirm that it has no job
/// (#452), leaves no place: the next one goes for the job, in the next pass.
#[tokio::test]
async fn a_runner_that_stays_does_not_count_as_given_up() -> Result<()> {
    let (fleet, runners) = jobs_of_another_pool(2, 1).await?;
    let database = &fleet.setup.app.database;
    let github: i64 = sqlx::query_scalar("SELECT github_runner_id FROM runners WHERE id=?")
        .bind(&runners[0])
        .fetch_one(database)
        .await?;
    fleet
        .setup
        .github_registrations
        .removal_answers
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(
            format!("/orgs/octo-org/actions/runners/{github}"),
            (500, json!({ "message": "It broke" })),
        );
    fleet.pass().await?;
    assert_eq!(left(database, &runners).await?, [0, 1], "the setup");
    seen_listening(&fleet.setup).await?;
    fleet.pass().await?;
    assert_eq!(left(database, &runners).await?, [0]);
    fleet.finish().await
}

/// Either of two machines could take the run's runner, and a warm runner fills
/// each. One of them goes, and the other machine's stays.
#[tokio::test]
async fn a_run_costs_one_runner_though_two_full_machines_could_take_it() -> Result<()> {
    let (mut fleet, mut runners) = full(Full::Machine, 1).await?;
    let second = fleet.add_machine(1, 1000).await?;
    let database = &fleet.setup.app.database;
    sql(
        database,
        "UPDATE runner_pools SET min_count=2,desired_count=2 WHERE id='pool-gh'",
    )
    .await?;
    runners.push(fleet.running().await?.0);
    assert_eq!(
        number(
            database,
            &format!(
                "SELECT COUNT(*) FROM workload_placements WHERE host_id='{second}' AND workload_id='{}'",
                runners[1]
            )
        )
        .await?,
        1,
        "the setup: the second warm runner is on the second machine"
    );
    later(database, 5).await?;
    seen_listening(&fleet.setup).await?;
    another_run(database, 100, 1).await?;
    let mut counts = left_after_each(&fleet, &runners, 1).await?;
    // The pool wants no more than the one that is left: only the run's request
    // waits.
    sql(
        database,
        "UPDATE runner_pools SET min_count=1,desired_count=1 WHERE id='pool-gh'",
    )
    .await?;
    counts.extend(left_after_each(&fleet, &runners, 3).await?);
    assert_eq!(counts, [1; 4], "warm runners left after each pass");
    fleet.finish().await
}

/// GitHub answers with an error about one runner, for as long as it takes. That
/// one stays. The other, which listens, goes in the same pass, whichever of them
/// is asked about first.
#[tokio::test]
async fn an_error_about_one_runner_does_not_keep_the_next() -> Result<()> {
    let mut wrong = Vec::new();
    for what in BOTH {
        for failing in [0, 1] {
            let (fleet, runners) = full(what, 2).await?;
            let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
            seen_listening(setup).await?;
            let path: String = sqlx::query_scalar(
                "SELECT '/orgs/octo-org/actions/runners/'||github_runner_id FROM runners WHERE id=?",
            )
            .bind(&runners[failing])
            .fetch_one(database)
            .await?;
            setup
                .github_registrations
                .runner_answers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(
                    path,
                    (
                        403,
                        json!({ "message": "This installation has been suspended" }),
                    ),
                );
            another_run(database, 100, 1).await?;
            fleet.pass().await?;
            let gone = [
                removed(database, &runners[failing]).await?,
                removed(database, &runners[1 - failing]).await?,
            ];
            if gone != [false, true] {
                wrong.push(format!(
                    "full {what:?}, an error about runner {failing}: (it, the other) went: {gone:?}"
                ));
            }
            fleet.finish().await?;
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    Ok(())
}
