//! Two pools for one label, each with machines of its own (#439): a run's start
//! request that only waits for a machine in one pool costs the run no place in
//! the other, once that one serves its job.

use super::blocked_starts::{last_heard, number, rows_in_service};
use super::silent_machines::another_run;
use super::*;

/// The machine of `pool-two`.
const OTHER_HOST: &str = "b1000000-0000-4000-8000-000000000101";

/// `pool-gh`, chosen first, with one place; `pool-two` with room for more, whose machine is full; and
/// run 100, which waits for `jobs` runners.
pub(crate) async fn two_pools(jobs: i64) -> Result<Fleet> {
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
pub(super) async fn pass_with(fleet: &Fleet, minutes: i64) -> Result<()> {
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
            &format!(
                "UPDATE runner_pools SET paused={paused},min_count={minimum} WHERE id='pool-gh'"
            ),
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
        // With a minimum of 1 the pool would fill the place with a plain runner,
        // which must not ask for one before its machine is back either.
        assert_eq!(
            number(
                database,
                "SELECT COUNT(*) FROM workload_intents WHERE pool_id='pool-gh' AND status='queued'"
            )
            .await?,
            0,
            "{why}: requests in the first pool meanwhile"
        );
        sql(
            database,
            "UPDATE runner_pools SET paused=0,state='idle' WHERE id='pool-gh'",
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
        "UPDATE runner_pools SET paused=0,state='idle' WHERE id='pool-gh'",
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

/// How many runners the machine `host` has room for, each of 1000.
async fn room(database: &SqlitePool, host: &str, runners: i64) -> Result<()> {
    sql(
        database,
        &format!(
            "UPDATE host_resource_domains SET cpu_millis={} WHERE host_id='{host}'",
            runners * 1000 + 500
        ),
    )
    .await
}

/// `fleet` with the runs' requests waiting in the other pool while the first one is
/// paused, and the first one taking work again. Answers those requests.
async fn moved_there_and_back(fleet: &Fleet, minimum: i64) -> Result<Vec<String>> {
    let database = &fleet.setup.app.database;
    sql(
        database,
        &format!("UPDATE runner_pools SET paused=1,min_count={minimum} WHERE id='pool-gh'"),
    )
    .await?;
    for _ in 0..2 {
        pass_with(fleet, 0).await?;
    }
    let waiting = waiting_in_the_other(database).await?;
    assert_eq!(waiting.len(), 1, "the setup: one request waits there");
    sql(
        database,
        "UPDATE runner_pools SET paused=0,state='idle' WHERE id='pool-gh'",
    )
    .await?;
    Ok(waiting)
}

/// Why the first pool's machine takes no runner now.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Refuses {
    Full,
    /// It has room, but prepares as many runners as it may at a time: that of the
    /// older job.
    BusyPreparing,
}

/// While the first pool's machine takes no runner, the run has a request in each
/// pool: whichever machine can take it first gets the run, and only that one. No
/// plain request waits in the first pool that would take the room there before the
/// run, but for one of an older job.
#[tokio::test]
async fn while_the_first_pools_machine_takes_none_the_run_waits_in_both_pools() -> Result<()> {
    for (refuses, first_opens, older_job) in [
        (Refuses::Full, true, false),
        (Refuses::Full, false, false),
        (Refuses::Full, false, true),
        (Refuses::BusyPreparing, true, true),
        (Refuses::BusyPreparing, false, true),
    ] {
        let what =
            format!("{refuses:?}, the first pool opens: {first_opens}, older job: {older_job}");
        let fleet = two_pools(1).await?;
        let database = &fleet.setup.app.database;
        let busy = refuses == Refuses::BusyPreparing;
        room(database, HOST, if busy { 2 } else { 0 }).await?;
        sql(
            database,
            "UPDATE runner_pools SET max_count=3 WHERE id='pool-gh'",
        )
        .await?;
        let waiting = moved_there_and_back(&fleet, 1).await?;
        if older_job {
            let older = run(90, "pull_request", "topic") + &job(900, 90, 30, LABEL);
            sql(database, &older).await?;
        }
        for round in 1..=3 {
            pass_with(&fleet, 0).await?;
            assert_eq!(
                (
                    rows_in_service(database, "pool-gh", Some(100)).await?,
                    plain_placed(database).await?,
                    waiting_in_the_other(database).await?
                ),
                (
                    i64::from(busy || !older_job),
                    i64::from(busy),
                    waiting.clone()
                ),
                "{what}, pass {round}: (the run's in the first pool, plain ones a machine took there, the run's request)"
            );
        }
        if !first_opens {
            room(database, OTHER_HOST, 1).await?;
        } else if !busy {
            room(database, HOST, 1).await?;
        } else {
            sql(
                database,
                &format!("UPDATE fleet_hosts SET max_pending_prepares=2 WHERE id='{HOST}'"),
            )
            .await?;
        }
        for round in 1..=3 {
            pass_with(&fleet, 0).await?;
            assert_eq!(
                (
                    rows_in_service(database, "pool-gh", Some(100)).await?,
                    rows_in_service(database, "pool-two", Some(100)).await?,
                    waiting_in_the_other(database).await?.len(),
                    placed_for_the_run(database).await?
                ),
                (i64::from(first_opens), i64::from(!first_opens), 0, 1),
                "{what}, pass {round} after that: (the run's in the first pool, in the other, requests there, placed)"
            );
        }
        fleet.finish().await?;
    }
    Ok(())
}

/// How many plain runners in service a machine of the first pool has taken. A plain
/// request may wait there behind the run's.
async fn plain_placed(database: &SqlitePool) -> Result<i64> {
    number(
        database,
        "SELECT COUNT(*) FROM workload_placements p JOIN runners r ON r.id=p.workload_id
          WHERE r.pool_id='pool-gh' AND r.target_run_id IS NULL AND r.deleted_at IS NULL",
    )
    .await
}

/// How many runners for run 100 a machine has taken.
pub(super) async fn placed_for_the_run(database: &SqlitePool) -> Result<i64> {
    number(
        database,
        "SELECT COUNT(*) FROM workload_placements p JOIN runners r ON r.id=p.workload_id WHERE r.target_run_id=100",
    )
    .await
}

/// The first pool serves both jobs of the run again, and its machine is full. The
/// request in the other pool stays until as many of the run's runners are placed as
/// it has jobs, and then no request is left.
#[tokio::test]
async fn a_run_with_two_jobs_keeps_its_request_until_both_have_a_runner() -> Result<()> {
    let fleet = two_pools(2).await?;
    let database = &fleet.setup.app.database;
    room(database, HOST, 0).await?;
    sql(
        database,
        "UPDATE runner_pools SET max_count=3 WHERE id='pool-gh'",
    )
    .await?;
    let waiting = moved_there_and_back(&fleet, 0).await?;
    for runners in 0..=2 {
        room(database, HOST, runners).await?;
        sql(
            database,
            &format!("UPDATE fleet_hosts SET max_pending_prepares=5 WHERE id='{HOST}'"),
        )
        .await?;
        for round in 1..=3 {
            pass_with(&fleet, 0).await?;
            // In the pass in which the first one is placed the second is not
            // asked for yet everywhere, so only the last pass counts for it.
            assert!(placed_for_the_run(database).await? <= runners);
            if runners < 2 {
                assert_eq!(
                    waiting_in_the_other(database).await?,
                    waiting,
                    "room for {runners}, pass {round}"
                );
            }
        }
        assert_eq!(placed_for_the_run(database).await?, runners);
    }
    assert_eq!(
        number(
            database,
            "SELECT COUNT(*) FROM workload_intents WHERE status='queued'"
        )
        .await?,
        0,
        "requests left with both jobs served"
    );
    fleet.finish().await
}

/// Both pools are first on shared machines, so each has a request for each of the three jobs
/// that it has a place for (#472). They get three runners, whichever pool's machine has
/// room, and no request is left.
#[tokio::test]
async fn a_run_with_several_requests_in_two_pools_gets_a_runner_for_each_job() -> Result<()> {
    for order in [[HOST, OTHER_HOST], [OTHER_HOST, HOST]] {
        let fleet = two_pools(3).await?;
        let database = &fleet.setup.app.database;
        room(database, HOST, 0).await?;
        sql(
            database,
            r#"UPDATE runner_pools SET max_count=3 WHERE id='pool-gh';
               UPDATE pool_execution_profiles SET config_json='{"first_on_shared_machines":true}';
               UPDATE fleet_hosts SET max_pending_prepares=5"#,
        )
        .await?;
        let paused = async |paused: bool| {
            let state = format!(
                "UPDATE runner_pools SET paused={},state='idle' WHERE id='pool-gh'",
                i64::from(paused)
            );
            sql(database, &state).await
        };
        paused(true).await?;
        pass_with(&fleet, 0).await?;
        paused(false).await?;
        pass_with(&fleet, 0).await?;
        assert_eq!(
            (
                waiting_in_the_first(database).await?.len(),
                waiting_in_the_other(database).await?.len()
            ),
            (3, 3),
            "{order:?}, the setup: requests (in the first pool, in the other)"
        );
        for (host, runners) in order.into_iter().zip([2, 5]) {
            room(database, host, runners).await?;
            for _ in 0..3 {
                pass_with(&fleet, 0).await?;
                assert!(placed_for_the_run(database).await? <= 3, "{order:?}");
            }
            let placed = placed_for_the_run(database).await?;
            assert_eq!(placed, 3.min(runners), "{order:?}, room on {host}");
        }
        let left = "SELECT COUNT(*) FROM workload_intents WHERE status='queued'";
        assert_eq!(number(database, left).await?, 0, "{order:?}: requests left");
        fleet.finish().await?;
    }
    Ok(())
}

/// Copies the start request `request` and its runner to `pool`.
pub(super) async fn same_request_in(
    database: &SqlitePool,
    request: &str,
    pool: &str,
) -> Result<()> {
    let (operation, runner) = (
        "d1000000-0000-4000-8000-000000000001",
        "d1000000-0000-4000-8000-000000000002",
    );
    let old: String = sqlx::query_scalar("SELECT workload_id FROM workload_intents WHERE id=?")
        .bind(request)
        .fetch_one(database)
        .await?;
    let platform: String = sqlx::query_scalar("SELECT profile_id FROM workload_intents WHERE id=?")
        .bind(request)
        .fetch_one(database)
        .await?;
    let its_platform = "d1000000-0000-4000-8000-000000000003";
    for (table, key, new) in [
        ("pool_execution_profiles", platform.as_str(), its_platform),
        ("fleet_operations", request, operation),
        ("runners", old.as_str(), runner),
        ("workload_intents", request, operation),
    ] {
        let columns: Vec<String> =
            sqlx::query_scalar("SELECT name FROM pragma_table_xinfo(?) WHERE hidden=0")
                .bind(table)
                .fetch_all(database)
                .await?;
        let values = columns
            .iter()
            .map(|column| match column.as_str() {
                "id" => format!("'{new}'"),
                "idempotency_key" | "name" => format!("{column}||'-copy'"),
                "workload_id" => format!("'{runner}'"),
                "pool_id" => format!("'{pool}'"),
                "profile_id" => format!("'{its_platform}'"),
                _ => column.clone(),
            })
            .collect::<Vec<_>>();
        sql(
            database,
            &format!(
                "INSERT INTO {table} ({}) SELECT {} FROM {table} WHERE id='{key}'",
                columns.join(","),
                values.join(",")
            ),
        )
        .await?;
        if table == "pool_execution_profiles" {
            sql(
                database,
                &format!(
                    "INSERT INTO profile_ci_targets (profile_id,target_id,enabled)
                       SELECT '{its_platform}',target_id,enabled FROM profile_ci_targets WHERE profile_id='{platform}'"
                ),
            )
            .await?;
        }
    }
    Ok(())
}

/// The run waits in two pools whose machines are full. Once a third pool has room it gets
/// the run (#400), and the requests in the full ones go.
#[tokio::test]
async fn a_run_that_waits_for_full_machines_goes_to_a_pool_with_room() -> Result<()> {
    let fleet = two_pools(1).await?;
    let database = &fleet.setup.app.database;
    room(database, HOST, 0).await?;
    moved_there_and_back(&fleet, 0).await?;
    sql(database, &pool("pool-three", 5, 30)).await?;
    switch(database, true).await?;
    for _ in 0..2 {
        pass_with(&fleet, 0).await?;
    }
    assert_eq!(
        (
            rows_in_service(database, "pool-gh", Some(100)).await?,
            rows_in_service(database, "pool-two", Some(100)).await?,
            rows_in_service(database, "pool-three", Some(100)).await?
        ),
        (0, 0, 1),
        "(in the first pool, in the second, in the third)"
    );
    fleet.finish().await
}

/// The run's request waits in two other pools, though it has one job. The first
/// pool that serves the job starts the run's runner all the same, and both go.
#[tokio::test]
async fn requests_in_two_other_pools_cost_the_run_no_place() -> Result<()> {
    let fleet = two_pools(1).await?;
    let database = &fleet.setup.app.database;
    // A third pool with room would get the run at once (#400), so it comes later.
    let waiting = moved_there_and_back(&fleet, 1).await?;
    sql(database, &pool("pool-three", 5, 30)).await?;
    switch(database, true).await?;
    same_request_in(database, &waiting[0], "pool-three").await?;
    fleet.fresh().await?;
    assert_eq!(
        demand(&fleet).await?.waiting_elsewhere.len(),
        2,
        "the setup"
    );
    for round in 1..=2 {
        pass_with(&fleet, 0).await?;
        assert_eq!(
            (
                rows_in_service(database, "pool-gh", Some(100)).await?,
                rows_in_service(database, "pool-gh", None).await?,
                rows_in_service(database, "pool-two", Some(100)).await?,
                rows_in_service(database, "pool-three", Some(100)).await?
            ),
            (1, 0, 0, 0),
            "pass {round}: (the run's in the first pool, plain ones there, in the second, in the third)"
        );
    }
    fleet.finish().await
}

/// One of the run's two jobs is cancelled while the other pool has a placed runner
/// and a request for it. The placed one is for the job that is left, so the first
/// pool needs none, though it counts that job now.
#[tokio::test]
async fn a_placed_runner_elsewhere_covers_the_job_whatever_waits_beside_it() -> Result<()> {
    let fleet = two_pools(2).await?;
    let database = &fleet.setup.app.database;
    let waiting = moved_there_and_back(&fleet, 0).await?;
    sql(
        database,
        "UPDATE runner_pools SET paused=1 WHERE id='pool-gh'",
    )
    .await?;
    room(database, OTHER_HOST, 1).await?;
    for _ in 0..3 {
        pass_with(&fleet, 0).await?;
    }
    assert_eq!(
        (
            placed_for_the_run(database).await?,
            waiting_in_the_other(database).await?.len()
        ),
        (1, 1),
        "the setup: one placed and one waiting, from {waiting:?}"
    );
    cancel(database, 1001).await?;
    sql(
        database,
        "UPDATE runner_pools SET paused=0,state='idle' WHERE id='pool-gh'",
    )
    .await?;
    fleet.fresh().await?;
    let wanted = demand(&fleet).await?.wanted;
    assert!(wanted.is_empty(), "the pool wants {wanted:?}");
    for _ in 0..2 {
        pass_with(&fleet, 0).await?;
        assert_eq!(rows_in_service(database, "pool-gh", Some(100)).await?, 0);
        assert_eq!(placed_for_the_run(database).await?, 1);
    }
    fleet.finish().await
}

/// The first pool runs on the built-in host. Its runner starts at once, so the
/// request that waits in the other pool goes with it.
#[tokio::test]
async fn the_built_in_host_takes_the_run_and_the_request_goes() -> Result<()> {
    let fleet = two_pools(1).await?;
    let database = &fleet.setup.app.database;
    moved_there_and_back(&fleet, 0).await?;
    sql(
        database,
        &format!(
            "UPDATE runner_pools SET paused=1,choose_first=0 WHERE id='pool-gh'; {}
             UPDATE runner_pools SET choose_first=1 WHERE id='ci';",
            pool("ci", 5, 1)
        ),
    )
    .await?;
    switch(database, true).await?;
    for round in 1..=2 {
        pass_with(&fleet, 0).await?;
        assert_eq!(
            (
                rows_in_service(database, "ci", Some(100)).await?,
                rows_in_service(database, "pool-two", Some(100)).await?,
                waiting_in_the_other(database).await?.len()
            ),
            (1, 0, 0),
            "pass {round}: (the run's on the built-in host, in the other pool, requests there)"
        );
    }
    fleet.finish().await
}

/// The first pool's one place, or the room of its machine in a pool with places
/// left, is held by a warm plain runner when that machine is back. It makes way for the run though the run's request waits in the other pool,
/// and the place, once the machine has proved it free, is the run's. Until then the
/// request stays.
#[tokio::test]
async fn a_warm_runner_makes_way_for_a_run_whose_request_waits_elsewhere() -> Result<()> {
    for places in [1, 3] {
        a_warm_runner_makes_way(places)
            .await
            .with_context(|| format!("the pool has {places} places"))?;
    }
    Ok(())
}

async fn a_warm_runner_makes_way(places: i64) -> Result<()> {
    let fleet = two_pools(0).await?;
    let database = &fleet.setup.app.database;
    sql(
        database,
        &format!("UPDATE runner_pools SET min_count=1,max_count={places} WHERE id='pool-gh'"),
    )
    .await?;
    room(database, HOST, 1).await?;
    let (warm, placed) = fleet.running().await?;
    later(database, 5).await?;
    seen_listening(&fleet.setup).await?;
    sql(database, &job(1000, 100, 1, &per_run(100))).await?;
    for _ in 0..2 {
        pass_with(&fleet, 11).await?;
    }
    let waiting = waiting_in_the_other(database).await?;
    assert_eq!(waiting.len(), 1, "the setup: the request waits there");
    for round in 1..=2 {
        pass_with(&fleet, 0).await?;
        assert_eq!(
            (
                number(
                    database,
                    &format!("SELECT deleted_at IS NOT NULL FROM runners WHERE id='{warm}'")
                )
                .await?,
                plain_placed(database).await?,
                waiting_in_the_other(database).await?
            ),
            (1, 0, waiting.clone()),
            "pass {round}: (the warm runner is gone, plain ones a machine took in its place, the run's request)"
        );
    }
    fleet.cleaned(placed).await?;
    pass_with(&fleet, 0).await?;
    assert_eq!(
        (
            rows_in_service(database, "pool-gh", Some(100)).await?,
            plain_placed(database).await?,
            rows_in_service(database, "pool-two", Some(100)).await?
        ),
        (1, 0, 0),
        "with the place free: (the run's in the first pool, plain ones there, the run's in the other)"
    );
    fleet.finish().await
}

/// What the first pool wants, as its pass reads it.
async fn demand(fleet: &Fleet) -> Result<gridops_core::PoolDemand> {
    let app = &fleet.setup.app;
    Ok(gridops_core::pool_demand(
        &app.database,
        "pool-gh",
        1,
        now_millis() - 2 * MINUTE,
        &app.sightings.last_shown(),
    )
    .await?)
}

/// The request goes only together with the runner that takes its place on the built-in
/// host: it stays if none is recorded. And one that a machine takes after the pool read its demand
/// covers the run, which then needs no other runner.
#[tokio::test]
async fn the_request_goes_only_with_the_record_of_the_runner() -> Result<()> {
    let fleet = two_pools(1).await?;
    let app = &fleet.setup.app;
    let database = &app.database;
    let waiting = moved_there_and_back(&fleet, 0).await?;
    fleet.fresh().await?;
    let demand = demand(&fleet).await?;
    let [gridops_core::RunnerPurpose::Run(run)] = demand.wanted.as_slice() else {
        anyhow::bail!("the pool wants {:?}", demand.wanted);
    };
    assert!(per_run::needs_runner(app, &demand, run).await?);
    let refused = sqlx::query("UPDATE runners SET name=name WHERE 0");
    assert!(!per_run::record_on_host(app, &demand, Some(run), refused).await?);
    assert_eq!(waiting_in_the_other(database).await?, waiting);

    room(database, OTHER_HOST, 1).await?;
    gridops_core::fleet::service::FleetService::new(database.clone())
        .admit_queued(&gridops_core::fleet::Principal::Reconciler, 100)
        .await?;
    assert!(waiting_in_the_other(database).await?.is_empty());
    assert!(!per_run::needs_runner(app, &demand, run).await?);
    for _ in 0..2 {
        pass_with(&fleet, 0).await?;
        assert_eq!(
            (
                rows_in_service(database, "pool-gh", Some(100)).await?,
                rows_in_service(database, "pool-two", Some(100)).await?
            ),
            (0, 1)
        );
    }
    fleet.finish().await
}

/// Three pools: a runner on its way in the third covers the job the first pool
/// serves, and the request in the other pool is for the job that one serves. So the
/// first starts none, and the request stays.
#[tokio::test]
async fn a_runner_in_a_third_pool_covers_the_job_and_the_request_stays() -> Result<()> {
    let fleet = two_pools(2).await?;
    let database = &fleet.setup.app.database;
    let waiting = moved_there_and_back(&fleet, 0).await?;
    let now = now_millis();
    sql(
        database,
        &format!(
            "{} INSERT INTO runners (id,pool_id,name,provider,ci_platform,os,architecture,status,ephemeral,configuration_version,runtime,
                 created_at,updated_at,target_run_id,target_run_label)
               VALUES ('third','pool-three','third','docker','github','linux','X64','starting',1,1,'vm',{now},{now},100,'{}');",
            pool("pool-three", 0, 30),
            per_run(100)
        ),
    )
    .await?;
    for round in 1..=3 {
        pass_with(&fleet, 0).await?;
        assert_eq!(
            (
                rows_in_service(database, "pool-gh", Some(100)).await?,
                rows_in_service(database, "pool-three", Some(100)).await?,
                waiting_in_the_other(database).await?
            ),
            (0, 1, waiting.clone()),
            "pass {round}: (the run's in the first pool, in the third, the request in the other)"
        );
    }
    fleet.finish().await
}

/// The machines take the requests they have room for, as between two passes.
pub(super) async fn machines_take_requests(fleet: &Fleet) -> Result<()> {
    fleet.fresh().await?;
    gridops_core::fleet::service::FleetService::new(fleet.setup.app.database.clone())
        .admit_queued(&gridops_core::fleet::Principal::Reconciler, 100)
        .await?;
    Ok(())
}

/// Run 100's requests in the first pool that wait for a machine.
async fn waiting_in_the_first(database: &SqlitePool) -> Result<Vec<String>> {
    Ok(sqlx::query_scalar(
        "SELECT i.id FROM workload_intents i JOIN runners r ON r.id=i.workload_id
          WHERE i.pool_id='pool-gh' AND i.status='queued' AND r.target_run_id=100 ORDER BY i.id",
    )
    .fetch_all(database)
    .await?)
}

/// How many runners for `run` that a machine has taken still wait for a job.
async fn placed_and_idle(database: &SqlitePool, run: i64) -> Result<i64> {
    number(
        database,
        &format!(
            "SELECT COUNT(*) FROM workload_placements p JOIN runners r ON r.id=p.workload_id
              WHERE r.target_run_id={run} AND r.busy=0 AND r.deleted_at IS NULL
                AND r.status IN ('starting','online','idle')"
        ),
    )
    .await
}

/// GitHub reports `job` as `status` on the runner `name`. The job's row is written
/// first, and the runner's only if `runner_too`.
pub(super) async fn job_reported(
    database: &SqlitePool,
    job: i64,
    status: &str,
    name: &str,
    runner_too: bool,
) -> Result<()> {
    let now = now_millis();
    sql(
        database,
        &format!(
            "UPDATE workflow_jobs SET status='{status}',runner_name='{name}',started_at={now},updated_at={now} WHERE id={job}"
        ),
    )
    .await?;
    if runner_too {
        associate_runner_with_job(database, job, status, None, Some(name), now).await?;
    }
    Ok(())
}

/// A runner that has had its job, or has just got it, takes no other. So the run's
/// request in the first pool stays when the other pool's machine takes a runner,
/// though the first one's row is still there and not busy.
#[tokio::test]
async fn a_runner_that_has_its_job_costs_the_run_no_request() -> Result<()> {
    for finished in [true, false] {
        let what = format!("the job is finished: {finished}");
        let fleet = two_pools(3).await?;
        let database = &fleet.setup.app.database;
        room(database, HOST, 1).await?;
        sql(
            database,
            "UPDATE runner_pools SET max_count=3 WHERE id='pool-gh'",
        )
        .await?;
        let (runner, _) = fleet.running().await?;
        let name: String = sqlx::query_scalar("SELECT name FROM runners WHERE id=?")
            .bind(&runner)
            .fetch_one(database)
            .await?;
        // The first pool can take no work for a while, so a request waits in both.
        for takes_work in [0, 1] {
            sql(
                database,
                &format!("UPDATE host_backends SET enabled={takes_work} WHERE host_id='{HOST}'"),
            )
            .await?;
            for _ in 0..2 {
                pass_with(&fleet, 0).await?;
            }
        }
        let first = waiting_in_the_first(database).await?;
        assert_eq!(
            (first.len(), waiting_in_the_other(database).await?.len()),
            (1, 1),
            "{what}, the setup: requests (in the first pool, in the other)"
        );

        if finished {
            job_reported(database, 1000, "in_progress", &name, true).await?;
            job_reported(database, 1000, "completed", &name, true).await?;
        } else {
            job_reported(database, 1000, "in_progress", &name, false).await?;
        }
        room(database, OTHER_HOST, 1).await?;
        machines_take_requests(&fleet).await?;
        assert_eq!(
            (
                waiting_in_the_other(database).await?.len(),
                waiting_in_the_first(database).await?
            ),
            (0, first),
            "{what}: one runner for two jobs, (requests in the other pool, in the first)"
        );
        room(database, HOST, 2).await?;
        machines_take_requests(&fleet).await?;
        assert_eq!(
            placed_for_the_run(database).await?,
            3,
            "{what}: a runner for each of the three jobs"
        );
        fleet.finish().await?;
    }
    Ok(())
}

/// The run waits in both pools, since the first one's machine is full. A younger
/// run that the other pool counts goes behind it there: the older one keeps its
/// request, and gets the other pool's next place.
#[tokio::test]
async fn a_younger_run_in_the_other_pool_goes_behind_the_request_there() -> Result<()> {
    let fleet = two_pools(1).await?;
    let database = &fleet.setup.app.database;
    room(database, HOST, 0).await?;
    let waiting = moved_there_and_back(&fleet, 0).await?;
    pass_with(&fleet, 0).await?;
    another_run(database, 101, 0).await?;
    for round in 1..=3 {
        pass_with(&fleet, 0).await?;
        assert_eq!(
            (
                waiting_in_the_first(database).await?.len(),
                waiting_in_the_other(database).await?
            ),
            (1, waiting.clone()),
            "pass {round}: (the older run's requests in the first pool, those in the other)"
        );
    }
    room(database, OTHER_HOST, 1).await?;
    for round in 1..=2 {
        pass_with(&fleet, 0).await?;
        assert_eq!(
            (
                placed_and_idle(database, 100).await?,
                placed_and_idle(database, 101).await?
            ),
            (1, 0),
            "pass {round} with a place in the other pool: placed for (the older run, the younger)"
        );
    }
    room(database, OTHER_HOST, 2).await?;
    sql(database, "UPDATE fleet_hosts SET max_pending_prepares=5").await?;
    for _ in 0..2 {
        pass_with(&fleet, 0).await?;
    }
    assert_eq!(
        (
            placed_and_idle(database, 100).await?,
            placed_and_idle(database, 101).await?
        ),
        (1, 1),
        "with a second place: placed for (the older run, the younger)"
    );
    fleet.finish().await
}

/// Three pools and two jobs: the first and the second pool count one job each, and
/// the third one's request is the spare one. The second pool's machine takes its
/// runner. The run still needs one, so its requests in both other pools stay, and
/// the first of them that a machine takes withdraws the last.
#[tokio::test]
async fn of_three_pools_the_one_that_counts_a_job_keeps_its_request() -> Result<()> {
    let fleet = two_pools(2).await?;
    let database = &fleet.setup.app.database;
    room(database, HOST, 0).await?;
    // A third pool with room would get the run at once (#400), so it comes later.
    let waiting = moved_there_and_back(&fleet, 0).await?;
    sql(database, &pool("pool-three", 5, 30)).await?;
    switch(database, true).await?;
    same_request_in(database, &waiting[0], "pool-three").await?;
    sql(
        database,
        &format!(
            "INSERT INTO profile_host_selectors (profile_id,kind,host_id)
               SELECT id,'host','{OTHER_HOST}' FROM pool_execution_profiles WHERE pool_id='pool-three';
             UPDATE workload_intents SET created_at=created_at+1 WHERE pool_id='pool-three';"
        ),
    )
    .await?;
    pass_with(&fleet, 0).await?;
    let requests = async || -> Result<Vec<String>> {
        Ok(sqlx::query_scalar(
            "SELECT pool_id FROM workload_intents WHERE status='queued' ORDER BY pool_id",
        )
        .fetch_all(database)
        .await?)
    };
    assert_eq!(
        requests().await?,
        ["pool-gh", "pool-three", "pool-two"],
        "the setup"
    );
    room(database, OTHER_HOST, 1).await?;
    machines_take_requests(&fleet).await?;
    assert_eq!(placed_for_the_run(database).await?, 1);
    assert_eq!(requests().await?, ["pool-gh", "pool-three"]);
    room(database, HOST, 1).await?;
    machines_take_requests(&fleet).await?;
    assert_eq!(placed_for_the_run(database).await?, 2);
    assert_eq!(requests().await?, Vec::<String>::new());
    fleet.finish().await
}

/// A request that waits for a job cancelled meanwhile is not placed once a machine
/// has room: the run's other runner covers the job that is left.
#[tokio::test]
async fn a_request_the_run_no_longer_needs_is_not_placed() -> Result<()> {
    let fleet = fleet(2).await?;
    let database = &fleet.setup.app.database;
    room(database, HOST, 1).await?;
    sql(database, "UPDATE fleet_hosts SET max_pending_prepares=5").await?;
    pass_with(&fleet, 0).await?;
    assert_eq!(
        (
            placed_for_the_run(database).await?,
            waiting_in_the_first(database).await?.len()
        ),
        (1, 1),
        "the setup: (placed, waiting)"
    );
    cancel(database, 1001).await?;
    room(database, HOST, 2).await?;
    machines_take_requests(&fleet).await?;
    assert_eq!(
        (
            placed_for_the_run(database).await?,
            waiting_in_the_first(database).await?.len()
        ),
        (1, 0),
        "(placed, waiting)"
    );
    for _ in 0..2 {
        pass_with(&fleet, 0).await?;
        assert_eq!(placed_for_the_run(database).await?, 1);
    }
    fleet.finish().await
}

/// One of the run's runners in the first pool is placed and one waits there, and
/// the request in the other pool is one more. The placed one's start fails: it gets
/// its replacement, which knows the machine that failed, whatever waits elsewhere.
#[tokio::test]
async fn a_failed_start_is_replaced_whatever_waits_in_another_pool() -> Result<()> {
    let fleet = two_pools(2).await?;
    let database = &fleet.setup.app.database;
    room(database, HOST, 1).await?;
    sql(
        database,
        "UPDATE runner_pools SET max_count=3 WHERE id='pool-gh'",
    )
    .await?;
    let waiting = moved_there_and_back(&fleet, 0).await?;
    pass_with(&fleet, 0).await?;
    assert_eq!(
        (
            placed_for_the_run(database).await?,
            waiting_in_the_first(database).await?.len(),
            waiting_in_the_other(database).await?
        ),
        (1, 1, waiting),
        "the setup: (placed, waiting in the first pool, in the other)"
    );
    let (_, placement) = fleet.newest().await?;
    fleet
        .failed(
            placement,
            "prepare_environment",
            FailureCode::Dependency,
            None,
        )
        .await?;
    pass_with(&fleet, 0).await?;
    let avoided: Vec<String> = sqlx::query_scalar(
        "SELECT avoid_host_ids_json FROM workload_intents WHERE retry_of_placement_id IS NOT NULL",
    )
    .fetch_all(database)
    .await?;
    assert_eq!(
        avoided,
        [json!([HOST]).to_string()],
        "the replacement and the machines it tries last"
    );
    room(database, HOST, 3).await?;
    room(database, OTHER_HOST, 3).await?;
    sql(database, "UPDATE fleet_hosts SET max_pending_prepares=5").await?;
    for round in 1..=3 {
        pass_with(&fleet, 0).await?;
        assert_eq!(
            placed_and_idle(database, 100).await?,
            2,
            "pass {round}: a runner for each job"
        );
    }
    fleet.finish().await
}

/// An accepted limit (`docs/per-run-runners.md`): the first pool's machine takes the
/// run's runner and fails every start. The other pool's request is gone by then, so
/// the run waits until that machine takes runners again, though the other pool has
/// room. It never has two runners, and gets its one then.
#[tokio::test]
async fn a_machine_that_fails_its_starts_holds_the_run_until_it_takes_runners_again() -> Result<()>
{
    let fleet = two_pools(1).await?;
    let database = &fleet.setup.app.database;
    moved_there_and_back(&fleet, 0).await?;
    pass_with(&fleet, 0).await?;
    for attempt in 1..=3 {
        assert_eq!(
            (
                placed_for_the_run(database).await?,
                waiting_in_the_other(database).await?.len()
            ),
            (attempt, 0),
            "attempt {attempt}: (placed so far, requests in the other pool)"
        );
        let (_, placement) = fleet.newest().await?;
        fleet
            .failed(
                placement,
                "prepare_environment",
                FailureCode::Dependency,
                None,
            )
            .await?;
        pass_with(&fleet, 0).await?;
    }
    room(database, OTHER_HOST, 1).await?;
    for round in 1..=2 {
        pass_with(&fleet, 0).await?;
        assert_eq!(
            (
                placed_and_idle(database, 100).await?,
                waiting_in_the_first(database).await?.len(),
                waiting_in_the_other(database).await?.len()
            ),
            (0, 1, 0),
            "pass {round} after three failures: (placed, waiting in the first pool, in the other)"
        );
    }
    sql(
        database,
        &format!(
            "UPDATE fleet_events SET created_at=created_at-{} WHERE kind='placement_failed'",
            16 * MINUTE
        ),
    )
    .await?;
    for round in 1..=2 {
        pass_with(&fleet, 0).await?;
        assert_eq!(
            (
                placed_and_idle(database, 100).await?,
                waiting_in_the_first(database).await?.len(),
                waiting_in_the_other(database).await?.len()
            ),
            (1, 0, 0),
            "pass {round} after 15 minutes: (placed, waiting in the first pool, in the other)"
        );
    }
    fleet.finish().await
}

/// An accepted limit (`docs/per-run-runners.md`): both machines are full with a warm
/// runner, and the run's one job costs both. The run gets one runner all the same,
/// and the other pool its minimum back.
#[tokio::test]
async fn one_job_can_cost_a_warm_runner_in_both_pools() -> Result<()> {
    let fleet = two_pools(0).await?;
    let database = &fleet.setup.app.database;
    for host in [HOST, OTHER_HOST] {
        room(database, host, 1).await?;
    }
    sql(
        database,
        "UPDATE runner_pools SET min_count=1,desired_count=1 WHERE id IN ('pool-gh','pool-two')",
    )
    .await?;
    pass_with(&fleet, 0).await?;
    let warm = placements(&fleet).await?;
    assert_eq!(warm.len(), 2, "the setup: a warm runner in each pool");
    for placement in &warm {
        fleet.prepared(*placement).await?;
    }
    pass_with(&fleet, 0).await?;
    for placement in &warm {
        fleet.started(*placement).await?;
    }
    pass_with(&fleet, 0).await?;
    later(database, 5).await?;
    seen_listening(&fleet.setup).await?;
    // The other pool's has connected a minute ago.
    let connected = |minutes: i64| {
        let at = now_millis() - minutes * MINUTE;
        format!(
            "UPDATE runners SET registered_at={at},updated_at={at} WHERE pool_id='pool-two' AND target_run_id IS NULL"
        )
    };
    sql(database, &connected(1)).await?;
    sql(database, &job(1000, 100, 1, &per_run(100))).await?;
    for _ in 0..2 {
        pass_with(&fleet, 11).await?;
    }
    let warm_left = async || -> Result<Vec<String>> {
        Ok(sqlx::query_scalar(
            "SELECT pool_id FROM runners WHERE target_run_id IS NULL AND status='online' AND deleted_at IS NULL ORDER BY pool_id",
        )
        .fetch_all(database)
        .await?)
    };
    assert_eq!(
        (
            warm_left().await?.len(),
            waiting_in_the_other(database).await?.len()
        ),
        (2, 1),
        "the setup: (warm runners, requests in the other pool)"
    );

    pass_with(&fleet, 0).await?;
    assert_eq!(warm_left().await?, ["pool-two"], "the first pool's went");
    sql(database, &connected(3)).await?;
    pass_with(&fleet, 0).await?;
    assert_eq!(warm_left().await?, Vec::<String>::new(), "and the other's");
    assert_eq!(placed_for_the_run(database).await?, 0);

    pass_with(&fleet, 0).await?;
    for placement in [
        placement_in(database, "pool-gh").await?,
        placement_in(database, "pool-two").await?,
    ] {
        fleet.cleaned(placement).await?;
        for round in 1..=2 {
            pass_with(&fleet, 0).await?;
            assert_eq!(
                (
                    placed_for_the_run(database).await?,
                    rows_in_service(database, "pool-gh", Some(100)).await?,
                    rows_in_service(database, "pool-two", Some(100)).await?
                ),
                (1, 1, 0),
                "pass {round}: (placed for the run, its runners in the first pool, in the other)"
            );
        }
    }
    assert_eq!(rows_in_service(database, "pool-two", None).await?, 1);
    fleet.finish().await
}

/// The placement of the pool's first runner.
async fn placement_in(
    database: &SqlitePool,
    pool: &str,
) -> Result<gridops_core::fleet::PlacementId> {
    let id: String = sqlx::query_scalar(
        "SELECT p.id FROM workload_placements p JOIN runners r ON r.id=p.workload_id
          WHERE r.pool_id=? ORDER BY p.created_at,p.rowid LIMIT 1",
    )
    .bind(pool)
    .fetch_one(database)
    .await?;
    Ok(id.parse()?)
}
