//! Pools that run on fleet machines only. What a mixed pool does for the turn of a
//! plain job ahead of a run (#432) is not for them: they go on as they did.

use super::blocked_starts::{add_platform, job_on, number, removed, rows_in_service, warm_fleet};
use super::*;

/// One pass, three minutes after the last one; the first machine has worked by the
/// next, and GitHub has shown the runners idle.
async fn round(fleet: &Fleet) -> Result<()> {
    fleet.pass().await?;
    let open: Vec<(String, String)> = sqlx::query_as(
        "SELECT c.placement_id,c.kind FROM host_commands c
           JOIN workload_placements p ON p.id=c.placement_id AND p.host_id=?
          WHERE c.state='pending' AND c.kind IN ('prepare_environment','start_runner','cleanup')
          ORDER BY c.cursor",
    )
    .bind(HOST)
    .fetch_all(&fleet.setup.app.database)
    .await?;
    for (placement, kind) in open {
        let placement = placement.parse()?;
        match kind.as_str() {
            "prepare_environment" => fleet.prepared(placement).await?,
            "start_runner" => fleet.started(placement).await?,
            _ => fleet.cleaned(placement).await?,
        }
    }
    later(&fleet.setup.app.database, 3).await?;
    seen_listening(&fleet.setup).await
}

/// With `queue_scale_factor` 2 every job asks for a second runner. Older plain jobs
/// that nobody takes have an idle runner each, and one runner more is idle: that one
/// makes way for the run, and for no new one of its own kind. In the second case the
/// first jobs' second runners would leave the last job none.
#[tokio::test]
async fn jobs_that_idle_runners_can_take_cost_the_run_no_place() -> Result<()> {
    let mut wrong = Vec::new();
    for (warm, jobs) in [(3, 2), (4, 3)] {
        let (fleet, _) = warm_fleet(warm, warm, usize::try_from(warm)?).await?;
        let database = &fleet.setup.app.database;
        switch(database, true).await?;
        let older = (0..jobs)
            .map(|index| job(2000 + index, 200, 30, LABEL))
            .collect::<String>();
        sql(
            database,
            &format!(
                "UPDATE runner_pools SET queue_scale_factor=2,idle_timeout_minutes=100000000 WHERE id='pool-gh';
                 {}{older}{}{}",
                run(200, "pull_request", "topic"),
                run(100, "pull_request", "topic"),
                job_on(1000, 100, 5, "x64")
            ),
        )
        .await?;
        later(database, PAST_GRACE).await?;
        seen_listening(&fleet.setup).await?;
        for _ in 0..8 {
            round(&fleet).await?;
        }
        let served = (
            rows_in_service(database, "pool-gh", Some(100)).await?,
            number(
                database,
                "SELECT COUNT(*) FROM runners WHERE pool_id='pool-gh' AND target_run_id IS NULL",
            )
            .await?,
        );
        if served != (1, warm) {
            wrong.push(format!(
                "{warm} warm runners, {jobs} older jobs: (runners for the run, plain runners so far) is {served:?}"
            ));
        }
        fleet.finish().await?;
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    Ok(())
}

/// The pool is full of warm x64 runners, and an older plain job asks for arm64. As
/// before, the warm runner makes way for the run.
#[tokio::test]
async fn a_run_goes_before_an_older_job_for_another_platform() -> Result<()> {
    let (fleet, runners) = warm_fleet(2, 2, 2).await?;
    let database = &fleet.setup.app.database;
    switch(database, true).await?;
    add_platform(database, false, 8000).await?;
    sql(
        database,
        &format!(
            "UPDATE runner_pools SET idle_timeout_minutes=100000000 WHERE id='pool-gh'; {}{}{}{}",
            run(200, "pull_request", "topic"),
            job(2000, 200, 8, &format!("{LABEL}\",\"arm64")),
            run(100, "pull_request", "topic"),
            job_on(1000, 100, 5, "x64")
        ),
    )
    .await?;
    later(database, PAST_GRACE).await?;
    seen_listening(&fleet.setup).await?;
    for _ in 0..5 {
        round(&fleet).await?;
    }
    let mut gone = 0;
    for runner in &runners {
        gone += usize::from(removed(database, runner).await?);
    }
    assert_eq!(
        (
            rows_in_service(database, "pool-gh", Some(100)).await?,
            rows_in_service(database, "pool-gh", None).await?,
            gone
        ),
        (1, 1, 1),
        "(runners for the run, plain runners, warm runners gone)"
    );
    fleet.finish().await
}
