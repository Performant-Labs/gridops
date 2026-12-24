//! One place costs one runner (#409). Once an idle runner of a machine has been
//! given up for a waiting request, its place is on its way back for that request
//! until the machine proves it gone. No other runner goes for it meanwhile, in
//! that pass or a later one, whatever kind of request it is. This is so while a
//! run waits; a pool that no run waits for gives up one per pass, as it always
//! did (#405).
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

/// The same with no run waiting, but a job of another pool that the warm runners
/// cannot take: one of them goes per pass while its request waits, as before there
/// were runners for one run. The request for the minimum alone, with no job
/// behind it, costs none (`warm_runner`, #405).
#[tokio::test]
async fn without_a_run_a_warm_runner_goes_in_each_pass_as_before() -> Result<()> {
    let (fleet, runners) = full(Full::Machine, 3).await?;
    let database = &fleet.setup.app.database;
    sql(
        database,
        "UPDATE runner_pools SET min_count=4,desired_count=4 WHERE id='pool-gh'",
    )
    .await?;
    a_job_of_another_pool_waits(database).await?;
    github_shows(&fleet.setup, "online", false).await?;
    fleet.pass().await?;
    assert_eq!(
        left(database, &runners).await?.len(),
        3,
        "the setup: no runner has listened for long enough yet"
    );
    seen_listening(&fleet.setup).await?;
    let counts = left_after_each(&fleet, &runners, 3).await?;
    assert_eq!(counts, [2, 1, 0], "warm runners left after each pass");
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
