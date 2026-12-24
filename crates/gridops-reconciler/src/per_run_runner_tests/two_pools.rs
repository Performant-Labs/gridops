//! Two pools for one label, each with machines of its own (#439): a run's start
//! request that only waits for a machine in one pool costs the run no place in
//! the other, once that one serves its job.

use super::blocked_starts::{last_heard, number, rows_in_service};
use super::*;

/// The machine of `pool-two`.
const OTHER_HOST: &str = "b1000000-0000-4000-8000-000000000101";

/// `pool-gh`, chosen first, with one place; `pool-two` with room for more, whose machine is full; and
/// run 100, which waits for `jobs` runners.
async fn two_pools(jobs: i64) -> Result<Fleet> {
    let mut fleet = fleet(jobs).await?;
    fleet.add_machine(1, 500).await?;
    let database = &fleet.setup.app.database;
    sql(
        database,
        r#"INSERT INTO runner_pools (id,installation_id,name,scope,image,provider,providers,labels,docker_image,tart_image,
               desired_count,min_count,max_count,idle_timeout_minutes,autoscaling_enabled,created_at,updated_at)
             SELECT 'pool-two',installation_id,'pool-two',scope,image,provider,providers,labels,docker_image,tart_image,
               0,0,5,idle_timeout_minutes,1,20,20 FROM runner_pools WHERE id='pool-gh'"#,
    )
    .await?;
    let target = gridops_core::fleet::targets::pool_targets(database, "pool-two")
        .await?
        .into_iter()
        .next()
        .context("pool-two has a fleet target")?;
    sql(
        database,
        &format!(
            "INSERT INTO pool_execution_profiles (id,pool_id,name,revision,enabled,runtime_kind,execution_os,architecture,mode,
                 requires_docker_socket,all_authorized_hosts,image,labels_json,cpu_millis,memory_mib,disk_bytes,placement,created_at,updated_at)
               SELECT 'c1000000-0000-4000-8000-000000000002','pool-two',name,revision,enabled,runtime_kind,execution_os,architecture,mode,
                 requires_docker_socket,0,image,labels_json,cpu_millis,memory_mib,disk_bytes,placement,2,2
                 FROM pool_execution_profiles WHERE pool_id='pool-gh' ORDER BY created_at LIMIT 1;
             INSERT INTO profile_ci_targets (profile_id,target_id,enabled)
               VALUES ('c1000000-0000-4000-8000-000000000002','{target}',1);
             UPDATE pool_execution_profiles SET all_authorized_hosts=0,placement='machines';
             INSERT INTO profile_host_selectors (profile_id,kind,host_id)
               SELECT id,'host',CASE pool_id WHEN 'pool-gh' THEN '{HOST}' ELSE '{OTHER_HOST}' END FROM pool_execution_profiles;
             UPDATE runner_pools SET choose_first=1,min_count=0,desired_count=1,max_count=1 WHERE id='pool-gh';"
        ),
    )
    .await?;
    switch(database, true).await?;
    Ok(fleet)
}

/// A pass while `pool-gh`'s machine was last heard `minutes` ago.
async fn pass_with(fleet: &Fleet, minutes: i64) -> Result<()> {
    fleet.fresh().await?;
    last_heard(&fleet.setup.app.database, HOST, minutes).await?;
    pass(&fleet.setup).await
}

/// `pool-two`'s requests that wait for a machine.
async fn waiting_in_the_other(database: &SqlitePool) -> Result<Vec<String>> {
    Ok(sqlx::query_scalar(
        "SELECT id FROM workload_intents WHERE pool_id='pool-two' AND status='queued' ORDER BY id",
    )
    .fetch_all(database)
    .await?)
}

/// The first pool can't take the run for a while, so the run's request waits in
/// the other one, whose machine is full. In the first pass in which the first pool
/// takes work again, the run gets the free place, not a plain runner, and the
/// request in the other pool goes. The run never has two runners.
#[tokio::test]
async fn a_request_that_waits_in_another_pool_costs_the_run_no_place() -> Result<()> {
    for (reason, minimum) in [
        ("the pool is paused", 1),
        ("the pool is paused", 0),
        ("its machine is away", 1),
        ("its machine is away", 0),
    ] {
        let why = format!("{reason}, minimum {minimum}");
        let fleet = two_pools(1).await?;
        let database = &fleet.setup.app.database;
        let paused = i64::from(reason == "the pool is paused");
        let away = if paused == 1 { 0 } else { 11 };
        sql(
            database,
            &format!("UPDATE runner_pools SET paused={paused} WHERE id='pool-gh'"),
        )
        .await?;
        for _ in 0..2 {
            pass_with(&fleet, away).await?;
        }
        assert_eq!(
            (
                rows_in_service(database, "pool-gh", Some(100)).await?,
                waiting_in_the_other(database).await?.len()
            ),
            (0, 1),
            "{why}, the setup: (runners in the first pool, requests in the other)"
        );
        // With a minimum of 1 the pool would fill the place with a plain runner.
        sql(
            database,
            &format!("UPDATE runner_pools SET paused=0,min_count={minimum} WHERE id='pool-gh'"),
        )
        .await?;
        for round in 1..=3 {
            pass_with(&fleet, 0).await?;
            assert_eq!(
                (
                    rows_in_service(database, "pool-gh", Some(100)).await?,
                    rows_in_service(database, "pool-gh", None).await?,
                    rows_in_service(database, "pool-two", Some(100)).await?,
                    waiting_in_the_other(database).await?.len()
                ),
                (1, 0, 0, 0),
                "{why}, pass {round} after that: (the run's in the first pool, plain ones there, the run's in the other, requests there)"
            );
        }
        assert_eq!(
            number(
                database,
                "SELECT COUNT(*) FROM workload_placements p JOIN workload_intents i ON i.id=p.intent_id WHERE i.pool_id='pool-gh'"
            )
            .await?,
            1,
            "{why}: a machine took the run's runner, once"
        );
        fleet.finish().await?;
    }
    Ok(())
}

/// The first pool has a place for one of the run's two jobs only. The request that
/// waits in the other pool is for the second one, and stays as it is.
#[tokio::test]
async fn a_request_for_a_job_the_other_pool_still_serves_stays() -> Result<()> {
    let fleet = two_pools(2).await?;
    let database = &fleet.setup.app.database;
    sql(
        database,
        "UPDATE runner_pools SET paused=1 WHERE id='pool-gh'",
    )
    .await?;
    for _ in 0..2 {
        pass_with(&fleet, 0).await?;
    }
    let waiting = waiting_in_the_other(database).await?;
    assert_eq!(
        waiting.len(),
        1,
        "the setup: one request waits per platform"
    );
    sql(
        database,
        "UPDATE runner_pools SET paused=0 WHERE id='pool-gh'",
    )
    .await?;
    for round in 1..=3 {
        pass_with(&fleet, 0).await?;
        assert_eq!(
            (
                rows_in_service(database, "pool-gh", Some(100)).await?,
                rows_in_service(database, "pool-two", Some(100)).await?,
                waiting_in_the_other(database).await?
            ),
            (1, 1, waiting.clone()),
            "pass {round}: (the run's in the first pool, in the other, the request there)"
        );
    }
    fleet.finish().await
}
