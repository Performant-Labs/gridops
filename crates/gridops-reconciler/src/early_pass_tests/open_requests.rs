//! A pool that is first on shared machines asks for a machine for every job that waits
//! (#472): with one open request at a time, a place that came free before the next pass
//! went to an ordinary pool, 5 times in one merge batch of 2026-12-24.

use super::*;

/// A full machine: three ordinary runners at work, and `jobs` ordinary jobs that have waited
/// nine minutes. Beside it the merge pool, for at most `most` runners, each for one run.
async fn full_machine(
    first: bool,
    jobs: i64,
    most: i64,
) -> Result<(Fleet, Vec<(String, PlacementId)>)> {
    let (fleet, runners) = fleet_with(3, 9).await?;
    room(&fleet, 3).await?;
    add_merge_pool(&fleet, first).await?;
    sql(
        database(&fleet),
        &format!(
            "UPDATE runners SET status='busy',busy=1 WHERE pool_id='pool-gh';
             UPDATE runner_pools SET per_run_runners=1,max_count={most} WHERE id='pool-first'"
        ),
    )
    .await?;
    for id in 0..jobs {
        plain_job(&fleet, 200 + id, 9, LABEL).await?;
    }
    Ok((fleet, runners))
}

/// Merge run `id`, `jobs` jobs of which have waited `minutes` for runners of their own.
async fn merge_run(fleet: &Fleet, id: i64, jobs: i64, minutes: i64) -> Result<()> {
    let label = format!("first--run-{id}");
    let jobs: String = (0..jobs)
        .map(|index| job(id * 10 + index, id, minutes, &label))
        .collect();
    sql(
        database(fleet),
        &(run(id, "merge_group", "gh-readonly-queue/main/pr-1") + &jobs),
    )
    .await
}

/// The runs of the merge pool's requests with this status, in the order they were made or,
/// once a machine took them, placed.
async fn runs(fleet: &Fleet, status: &str) -> Result<Vec<i64>> {
    Ok(sqlx::query_scalar(
        "SELECT r.target_run_id FROM workload_intents i JOIN runners r ON r.id=i.workload_id
           LEFT JOIN workload_placements p ON p.workload_id=r.id
          WHERE i.pool_id='pool-first' AND i.status=? ORDER BY p.rowid,i.created_at,i.rowid",
    )
    .bind(status)
    .fetch_all(database(fleet))
    .await?)
}

/// The batch: ordinary requests wait longer than the merge's three jobs, and three places
/// come free one after the other before the next pass. All go to the merge. A pool without
/// the setting keeps one request open for its runs.
#[tokio::test]
async fn places_that_come_free_before_the_next_pass_all_go_to_the_merge() -> Result<()> {
    for first in [true, false] {
        let (fleet, runners) = full_machine(first, 3, 5).await?;
        merge_run(&fleet, 300, 3, 1).await?;
        fleet.pass().await?;
        let open = if first { 3 } else { 1 };
        assert_eq!(both(&fleet).await?, [(3, 3), (0, open)], "first: {first}");
        for (runner, job) in runners.iter().zip(1..) {
            ends(&fleet, runner, job).await?;
        }
        let [ordinary, merges] = both(&fleet).await?;
        if first {
            assert_eq!((ordinary, merges), ((3, 3), (3, 0)), "no pass, no round");
        } else {
            assert!(merges.0 <= 1, "one request, one place: {merges:?}");
        }
        fleet.finish().await?;
    }
    Ok(())
}

/// Two runs wait: the older one gets all its runners first.
#[tokio::test]
async fn the_older_run_gets_its_runners_first() -> Result<()> {
    let (fleet, runners) = full_machine(true, 0, 5).await?;
    merge_run(&fleet, 301, 2, 1).await?;
    merge_run(&fleet, 300, 2, 9).await?;
    fleet.pass().await?;
    assert_eq!(runs(&fleet, "queued").await?, [300, 300, 301, 301]);
    for (runner, job) in runners.iter().zip(1..) {
        ends(&fleet, runner, job).await?;
    }
    assert_eq!(runs(&fleet, "admitted").await?, [300, 300, 301]);
    fleet.finish().await
}

/// An older run comes later. Its request goes before those of the younger run, which are
/// withdrawn for it and made again at once, in a pass as in a round.
#[tokio::test]
async fn requests_withdrawn_for_an_older_run_are_made_again_at_once() -> Result<()> {
    for early in [false, true] {
        let (fleet, _runners) = full_machine(true, 0, 5).await?;
        merge_run(&fleet, 301, 2, 1).await?;
        fleet.pass().await?;
        assert_eq!(runs(&fleet, "queued").await?, [301, 301]);
        merge_run(&fleet, 300, 1, 9).await?;
        if early {
            round(&fleet).await?;
        } else {
            fleet.pass().await?;
        }
        assert_eq!(
            runs(&fleet, "queued").await?,
            [300, 301, 301],
            "early: {early}"
        );
        assert_eq!(runs(&fleet, "cancelled").await?, [301, 301], "each once");
        fleet.pass().await?;
        assert_eq!(
            runs(&fleet, "cancelled").await?,
            [301, 301],
            "and never again"
        );
        fleet.finish().await?;
    }
    Ok(())
}

/// One of three jobs is cancelled while the requests wait. The run gets two runners, the
/// third request goes, and its place is the ordinary pool's.
#[tokio::test]
async fn a_cancelled_jobs_request_starts_no_runner() -> Result<()> {
    let (fleet, runners) = full_machine(true, 1, 5).await?;
    merge_run(&fleet, 300, 3, 1).await?;
    fleet.pass().await?;
    assert_eq!(both(&fleet).await?, [(3, 1), (0, 3)], "the setup");
    sql(
        database(&fleet),
        "UPDATE workflow_jobs SET status='completed',conclusion='cancelled' WHERE id=3002",
    )
    .await?;
    for (runner, job) in runners.iter().zip(1..) {
        ends(&fleet, runner, job).await?;
    }
    assert_eq!(both(&fleet).await?, [(4, 0), (2, 0)]);
    fleet.finish().await
}

/// The pool never has more requests open than places, so none waits that it could not use.
#[tokio::test]
async fn no_more_requests_wait_than_the_pool_has_places() -> Result<()> {
    let (fleet, runners) = full_machine(true, 1, 2).await?;
    merge_run(&fleet, 300, 4, 1).await?;
    for _ in 0..2 {
        fleet.pass().await?;
        assert_eq!(both(&fleet).await?, [(3, 1), (0, 2)]);
    }
    for (runner, job) in runners.iter().zip(1..) {
        ends(&fleet, runner, job).await?;
    }
    assert_eq!(both(&fleet).await?, [(4, 0), (2, 0)]);
    fleet.finish().await
}
