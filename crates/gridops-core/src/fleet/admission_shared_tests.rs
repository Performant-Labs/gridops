//! A place on a shared machine that comes free in the middle of a slice still goes to the
//! pool that is first there (#461): on 2026-12-24 a place freed within a second of the merge
//! pool's try went to the next request in the slice, an ordinary one.

use super::*;

const MERGES: &str = "40000000-0000-4000-8000-000000000011";
const OTHERS: &str = "40000000-0000-4000-8000-000000000012";

/// The machine has two places: the fixture's runner holds one, and a runner of the ordinary
/// pool gets the other. Beside that pool there are `merges`, which is first on shared machines
/// and whose runners reserve `merge_cpu`, and `others`, which had no place yet.
async fn full_machine(merge_cpu: i64) -> Result<Database> {
    let database = Database::ready().await?;
    configure_default(&database).await?;
    sqlx::raw_sql(
        "UPDATE host_resource_domains SET cpu_millis=100000,memory_mib=100000,disk_bytes=1000000000000;
         UPDATE host_resource_domains SET cpu_millis=2000 WHERE id='11000000-0000-4000-8000-000000000001';",
    )
    .execute(&database.pool)
    .await?;
    for (pool, profile, cpu, config) in [
        (
            "merges",
            MERGES,
            merge_cpu,
            r#"{"first_on_shared_machines":true}"#,
        ),
        ("others", OTHERS, 1000, "{}"),
    ] {
        sqlx::query(
            "INSERT INTO runner_pools
             (id,installation_id,name,scope,labels,image,provider,providers,macos_runtime,created_at,updated_at)
             VALUES (?1,1,?1,'repository','[\"self-hosted\"]','runner:fixture','docker','[\"docker\"]','native',1,1)",
        )
        .bind(pool)
        .execute(&database.pool)
        .await?;
        sqlx::query(
            "INSERT INTO runner_pool_repositories (pool_id,repository_id,created_at) VALUES (?,10,1)",
        )
        .bind(pool)
        .execute(&database.pool)
        .await?;
        sqlx::query(
            "INSERT INTO pool_execution_profiles
             (id,pool_id,name,enabled,runtime_kind,execution_os,architecture,mode,all_authorized_hosts,
              image,labels_json,config_json,cpu_millis,memory_mib,disk_bytes,created_at,updated_at)
             VALUES (?1,?2,?2,1,'docker','linux','arm64','ephemeral',1,
                     'runner:fixture','[\"self-hosted\"]',?3,?4,1024,1073741824,1,1)",
        )
        .bind(profile)
        .bind(pool)
        .bind(config)
        .bind(cpu)
        .execute(&database.pool)
        .await?;
        sqlx::query("INSERT INTO profile_ci_targets (profile_id,target_id) VALUES (?,?)")
            .bind(profile)
            .bind(TARGET)
            .execute(&database.pool)
            .await?;
    }
    sqlx::query("UPDATE runner_pools SET max_count=50")
        .execute(&database.pool)
        .await?;
    ask(&database, "ordinary-placed", "legacy-pool", PROFILE).await?;
    assert_eq!(slice(&database, 100).await?, 1, "the last place");
    Ok(database)
}

async fn ask(database: &Database, key: &str, pool: &str, profile: &str) -> Result<()> {
    FleetService::new(database.pool.clone())
        .submit_intent(
            &principal(),
            request_for(key, &Uuid::new_v4().to_string(), pool, profile, TARGET)?,
        )
        .await?;
    // The next request is a younger one.
    tokio::time::sleep(Duration::from_millis(3)).await;
    Ok(())
}

async fn slice(database: &Database, limit: usize) -> Result<usize> {
    Ok(FleetService::new(database.pool.clone())
        .run_scheduling_slice(&Principal::Reconciler, ScanLimit::new(limit)?)
        .await?
        .admitted)
}

/// The pools that got a place since the machine was full, in order.
async fn placed(database: &Database) -> Result<Vec<String>> {
    Ok(sqlx::query_scalar(
        "SELECT i.pool_id FROM workload_placements p JOIN workload_intents i ON i.id=p.intent_id
          WHERE p.id!=? ORDER BY p.rowid LIMIT -1 OFFSET 1",
    )
    .bind(FIXTURE_PLACEMENT)
    .fetch_all(&database.pool)
    .await?)
}

/// Ends the fixture's runner at the moment a request of `pool` finds the machine full.
async fn ends_when_refused(database: &Database, pool: &str) -> Result<()> {
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "CREATE TRIGGER ends AFTER UPDATE OF reason_code ON workload_intents
           WHEN NEW.pool_id='{pool}' AND NEW.reason_code IS NOT NULL BEGIN
           UPDATE workload_placements SET local_absence_proven_at=1,delayed_starts_excluded_at=1,state='cleaned'
            WHERE id='{FIXTURE_PLACEMENT}' AND state!='cleaned';
           UPDATE capacity_allocations SET state='released',released_at=1
            WHERE placement_id='{FIXTURE_PLACEMENT}' AND state!='released';
         END;"
    )))
    .execute(&database.pool)
    .await?;
    Ok(())
}

/// The merge pool's request is tried first and finds the machine full; the fixture's runner
/// ends right then, before the slice comes to the ordinary request.
#[tokio::test]
async fn a_place_freed_in_the_middle_of_a_slice_goes_to_the_first_pool() -> Result<()> {
    let database = full_machine(1000).await?;
    ask(&database, "ordinary", "legacy-pool", PROFILE).await?;
    ask(&database, "merge", "merges", MERGES).await?;
    ends_when_refused(&database, "merges").await?;
    assert_eq!(slice(&database, 100).await?, 1);
    assert_eq!(placed(&database).await?, ["merges"]);
    assert_eq!(
        slice(&database, 100).await?,
        0,
        "the ordinary request waits"
    );
    database.close().await
}

/// A request that isn't in the slice, as one made since it was read, counts as well.
#[tokio::test]
async fn a_request_outside_the_slice_still_goes_first() -> Result<()> {
    let database = full_machine(1000).await?;
    ask(&database, "ordinary", "legacy-pool", PROFILE).await?;
    ask(&database, "merge", "merges", MERGES).await?;
    settle_fixture_placement(&database).await?;
    assert_eq!(
        slice(&database, 1).await?,
        1,
        "the slice holds the ordinary request only"
    );
    assert_eq!(placed(&database).await?, ["merges"]);
    database.close().await
}

/// The others don't starve: a platform that had no place for an hour takes its turn, and a
/// place that is too small for the first pool's runner is not held for it.
#[tokio::test]
async fn a_turn_and_a_place_too_small_for_the_first_pool_go_to_the_others() -> Result<()> {
    let database = full_machine(1000).await?;
    ask(&database, "merge", "merges", MERGES).await?;
    ask(&database, "other", "others", OTHERS).await?;
    settle_fixture_placement(&database).await?;
    assert_eq!(slice(&database, 100).await?, 1);
    assert_eq!(placed(&database).await?, ["others"], "its turn");
    database.close().await?;

    let database = full_machine(1500).await?;
    ask(&database, "ordinary", "legacy-pool", PROFILE).await?;
    ask(&database, "merge", "merges", MERGES).await?;
    settle_fixture_placement(&database).await?;
    assert_eq!(slice(&database, 100).await?, 1);
    assert_eq!(
        placed(&database).await?,
        ["legacy-pool"],
        "too small for a merge"
    );
    database.close().await
}

/// A platform that had no place for an hour keeps its turn when the place comes free after its
/// try: neither the merge pool's request nor an ordinary one takes it.
#[tokio::test]
async fn a_turn_that_is_due_gets_a_place_freed_in_the_middle_of_a_slice() -> Result<()> {
    for refused in ["others", "merges"] {
        let database = full_machine(1000).await?;
        ask(&database, "ordinary", "legacy-pool", PROFILE).await?;
        ask(&database, "merge", "merges", MERGES).await?;
        ask(&database, "other", "others", OTHERS).await?;
        ends_when_refused(&database, refused).await?;
        assert_eq!(slice(&database, 100).await?, 1);
        assert_eq!(
            placed(&database).await?,
            ["others"],
            "freed after {refused}"
        );
        database.close().await?;
    }
    Ok(())
}

/// A merge request made for an older version of the platform finds no place. It doesn't speak
/// for the newer request behind it.
#[tokio::test]
async fn an_outdated_request_hides_no_newer_one() -> Result<()> {
    let database = full_machine(1000).await?;
    ask(&database, "ordinary", "legacy-pool", PROFILE).await?;
    ask(&database, "outdated", "merges", MERGES).await?;
    sqlx::query("UPDATE pool_execution_profiles SET revision=2 WHERE id=?")
        .bind(MERGES)
        .execute(&database.pool)
        .await?;
    let mut newer = request_for(
        "merge",
        &Uuid::new_v4().to_string(),
        "merges",
        MERGES,
        TARGET,
    )?;
    newer.expected_profile_revision = Some(2);
    FleetService::new(database.pool.clone())
        .submit_intent(&principal(), newer)
        .await?;
    settle_fixture_placement(&database).await?;
    assert_eq!(slice(&database, 1).await?, 1);
    let revision: i64 = sqlx::query_scalar(
        "SELECT expected_profile_revision FROM workload_intents
          WHERE pool_id='merges' AND status='admitted'",
    )
    .fetch_one(&database.pool)
    .await?;
    assert_eq!(revision, 2);
    database.close().await
}

/// How long the write lock is held for an ordinary request while many of the first pool wait
/// and none fits (#472). Prints the times: `cargo test -- --ignored --nocapture lock_time`.
#[tokio::test]
#[ignore = "a measurement"]
async fn lock_time_with_many_requests_of_the_first_pool() -> Result<()> {
    for waiting in [1, 20, 100, 400] {
        let database = full_machine(1500).await?;
        ask(&database, "ordinary", "legacy-pool", PROFILE).await?;
        for n in 0..waiting {
            ask(&database, &format!("merge-{n}"), "merges", MERGES).await?;
        }
        settle_fixture_placement(&database).await?;
        let ordinary: String = sqlx::query_scalar(
            "SELECT id FROM workload_intents WHERE status='queued' AND pool_id='legacy-pool'",
        )
        .fetch_one(&database.pool)
        .await?;
        let mut tx = database.pool.begin_with("BEGIN IMMEDIATE").await?;
        let started = std::time::Instant::now();
        let served =
            crate::fleet::admission::serve_ahead(&mut tx, &Principal::Reconciler, &ordinary, 2)
                .await?;
        let took = started.elapsed();
        println!("{waiting} waiting: {took:?}");
        assert!(took < std::time::Duration::from_millis(500), "{took:?}");
        assert_eq!(served, 0);
        tx.rollback().await?;
        database.close().await?;
    }
    Ok(())
}
