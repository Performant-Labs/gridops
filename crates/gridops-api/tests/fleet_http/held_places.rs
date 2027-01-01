//! #448: the runners that keep a place GitHub gives no answer about, in the pool's capacity
//! answer (`silentRunners`) and in the runners list. Both are read only.
//!
//! The events are written directly, as the reconciler records them (#434).

use super::{placement::seed_pool, *};
use std::collections::BTreeMap;

const LATE: &str = "runner.github_unanswered";
const LIMIT: &str = "runner.github_unanswered_limit";
const ANSWERED: &str = "runner.github_answered";

const MACHINE: &str = "44800000-0000-4000-8000-000000000001";
const TARGET: &str = "44800000-0000-4000-8000-0000000000f1";

/// The first of the made-up times: 2027-01-15T08:00:00Z.
const START: i64 = 1_800_000_000_000;
const MINUTE: i64 = 60_000;

const fn minute(number: i64) -> i64 {
    START + number * MINUTE
}

async fn sql(f: &Fixture, sql: String) -> Result<()> {
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
        .execute(&f.database)
        .await?;
    Ok(())
}

/// The fleet platform of a pool.
fn profile(pool: &str) -> String {
    format!("{pool}-profile")
}

/// `fleet-pool` and `pool-b`, and `machine-1`. Its runners draw on two resource domains, one
/// inside the other, so each placement has two capacity allocations.
async fn fleet() -> Result<Fixture> {
    let f = Fixture::new().await?;
    seed_pool(&f).await?;
    sql(
        &f,
        format!(
            "INSERT INTO runner_pools (id,installation_id,repository_id,name,scope,provider,providers,labels,image,docker_image,tart_image,created_at,updated_at)
               VALUES ('pool-b',1,10,'pool-b','repository','docker','[\"docker\"]','[\"self-hosted\"]','runner:fixture','runner:fixture','macos',1,1);
             INSERT INTO runner_pool_repositories (pool_id,repository_id,created_at) VALUES ('pool-b',10,1);
             INSERT INTO fleet_hosts (id,name,host_os,architecture,enrollment_state,lifecycle_state,created_at,updated_at)
               VALUES ('{MACHINE}','machine-1','linux','x64','approved','active',1,1);
             INSERT INTO host_resource_domains (id,host_id,parent_domain_id,name,cpu_millis,memory_mib,disk_bytes)
               VALUES ('{MACHINE}-root','{MACHINE}',NULL,'Physical',16000,32768,107374182400),
                      ('{MACHINE}-inner','{MACHINE}','{MACHINE}-root','Docker',16000,32768,107374182400);
             INSERT INTO host_backends (id,host_id,domain_id,runtime_kind,execution_os,architecture,readiness,enabled,created_at,updated_at)
               VALUES ('{MACHINE}-backend','{MACHINE}','{MACHINE}-inner','docker','linux','x64','ready',1,1,1);
             INSERT INTO fleet_ci_targets (id,kind,canonical_key,installation_id,repository_id)
               VALUES ('{TARGET}','github_repository','test:448',1,10);"
        ),
    )
    .await?;
    for pool in ["fleet-pool", "pool-b"] {
        let profile = profile(pool);
        sql(
            &f,
            format!(
                "INSERT INTO pool_execution_profiles (id,pool_id,name,enabled,runtime_kind,execution_os,architecture,mode,
                   all_authorized_hosts,image,cpu_millis,memory_mib,disk_bytes,placement,created_at,updated_at)
                 VALUES ('{profile}','{pool}','linux-x64',1,'docker','linux','x64','ephemeral',1,'runner:fixture',1000,1024,0,'machines',1,1);
                 INSERT INTO profile_ci_targets (profile_id,target_id) VALUES ('{profile}','{TARGET}');"
            ),
        )
        .await?;
    }
    Ok(f)
}

/// An idle runner of `pool` in service, without a machine.
async fn runner(f: &Fixture, pool: &str, name: &str) -> Result<()> {
    sql(
        f,
        format!(
            "INSERT INTO runners (id,pool_id,target_repository_id,name,provider,ci_platform,os,architecture,status,busy,ephemeral,configuration_version,created_at,updated_at)
               VALUES ('{name}','{pool}',10,'{name}','docker','github','linux','x64','online',0,1,1,1,1);"
        ),
    )
    .await
}

/// An idle runner of `pool` in service on `machine-1`, which holds its capacity there.
async fn placed(f: &Fixture, pool: &str, name: &str) -> Result<()> {
    runner(f, pool, name).await?;
    let profile = profile(pool);
    sql(
        f,
        format!(
            "INSERT INTO fleet_operations (id,kind,principal_kind,principal_scope,idempotency_key,request_hash,status,created_at,updated_at)
               VALUES ('{name}','submit_workload','autoscaler','autoscaler:test','{name}','test','succeeded',1,1);
             INSERT INTO workload_intents (id,workload_id,generation,kind,pool_id,profile_id,target_id,expected_profile_revision,status,created_at,updated_at)
               VALUES ('{name}','{name}',1,'ci_runner','{pool}','{profile}','{TARGET}',1,'admitted',1,1);
             INSERT INTO workload_placements (id,intent_id,workload_id,generation,host_id,backend_id,host_epoch,profile_revision,target_id,config_snapshot_json,cpu_millis,memory_mib,disk_bytes,state,created_at,updated_at)
               VALUES ('{name}','{name}','{name}',1,'{MACHINE}','{MACHINE}-backend',1,1,'{TARGET}','{{}}',1000,1024,0,'running',1,1);
             INSERT INTO capacity_allocations (id,placement_id,host_id,backend_id,host_epoch,domain_id,policy_revision,cpu_millis,memory_mib,disk_bytes,state,created_at,updated_at)
               VALUES ('{name}-inner','{name}','{MACHINE}','{MACHINE}-backend',1,'{MACHINE}-inner',1,1000,1024,0,'committed',1,1),
                      ('{name}-root','{name}','{MACHINE}','{MACHINE}-backend',1,'{MACHINE}-root',1,1000,1024,0,'committed',1,1);"
        ),
    )
    .await
}

/// The reconciler records `event` about `runner` at `at`.
async fn event(f: &Fixture, runner: &str, event: &str, at: i64) -> Result<()> {
    sqlx::query(
        "INSERT INTO runner_events (id,runner_id,pool_id,level,event,message,created_at)
           SELECT ?,id,pool_id,'warning',?,'made up',? FROM runners WHERE id=?",
    )
    .bind(Uuid::new_v4().to_string())
    .bind(event)
    .bind(at)
    .bind(runner)
    .execute(&f.database)
    .await?;
    Ok(())
}

/// Three runners of `fleet-pool` keep a place, the earliest marked at minute 3, and one of
/// `pool-b`, marked at minute 9. Every other runner lacks one thing for it and was marked at
/// minute 0, so that counting it moves the time too.
async fn silent_runners_and_others() -> Result<Fixture> {
    let f = fleet().await?;
    placed(&f, "fleet-pool", "marked-twice").await?;
    event(&f, "marked-twice", LIMIT, minute(5)).await?;
    event(&f, "marked-twice", LIMIT, minute(7)).await?;
    placed(&f, "fleet-pool", "marked-again-after-an-answer").await?;
    event(&f, "marked-again-after-an-answer", LIMIT, minute(1)).await?;
    event(&f, "marked-again-after-an-answer", ANSWERED, minute(2)).await?;
    event(&f, "marked-again-after-an-answer", LIMIT, minute(3)).await?;
    placed(&f, "fleet-pool", "being-released").await?;
    event(&f, "being-released", LIMIT, minute(4)).await?;
    sql(
        &f,
        "UPDATE capacity_allocations SET state='releasing' WHERE placement_id='being-released';"
            .to_owned(),
    )
    .await?;
    placed(&f, "pool-b", "of-another-pool").await?;
    event(&f, "of-another-pool", LIMIT, minute(9)).await?;

    for (name, change) in [
        (
            "released",
            "UPDATE workload_placements SET state='cleaned',local_absence_proven_at=2,delayed_starts_excluded_at=2 WHERE id='released';
             UPDATE capacity_allocations SET state='released',released_at=2 WHERE placement_id='released';",
        ),
        ("gone", "UPDATE runners SET deleted_at=2 WHERE id='gone';"),
        (
            "out-of-service",
            "UPDATE runners SET status='offline' WHERE id='out-of-service';",
        ),
        (
            "busy",
            "UPDATE runners SET status='busy',busy=1 WHERE id='busy';",
        ),
    ] {
        placed(&f, "fleet-pool", name).await?;
        event(&f, name, LIMIT, minute(0)).await?;
        sql(&f, change.to_owned()).await?;
    }
    placed(&f, "fleet-pool", "answered").await?;
    event(&f, "answered", LIMIT, minute(0)).await?;
    event(&f, "answered", ANSWERED, minute(1)).await?;
    placed(&f, "fleet-pool", "only-late").await?;
    event(&f, "only-late", LATE, minute(0)).await?;
    placed(&f, "fleet-pool", "ordinary").await?;
    runner(&f, "fleet-pool", "without-a-machine").await?;
    event(&f, "without-a-machine", LIMIT, minute(0)).await?;
    Ok(f)
}

async fn get(f: &Fixture, url: String) -> Result<Value> {
    Ok(f.client
        .get(url)
        .header(header::COOKIE, &f.cookie)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?)
}

async fn capacity(f: &Fixture, pool: &str) -> Result<Value> {
    get(f, f.url(&format!("/pools/{pool}/capacity"))).await
}

/// The mark and its time of every runner the list shows, by name.
async fn marks(f: &Fixture) -> Result<BTreeMap<String, (Value, Value)>> {
    let list = get(f, format!("{}/api/v1/runners?page=1&perPage=50", f.origin)).await?;
    list["items"]
        .as_array()
        .context("items")?
        .iter()
        .map(|item| {
            let field = |name: &str| item.get(name).cloned().unwrap_or(json!("not sent"));
            Ok((
                item["name"].as_str().context("name")?.to_owned(),
                (field("unansweredPlaceHeld"), field("unansweredSince")),
            ))
        })
        .collect()
}

/// A runner counts once however many allocations its placement holds. One whose place is
/// released, that is gone, has a job, was answered since or was only late does not count.
#[tokio::test]
async fn the_capacity_answer_counts_the_places_silent_runners_hold_and_since_when() -> Result<()> {
    let f = silent_runners_and_others().await?;
    let read = capacity(&f, "fleet-pool").await?;
    assert_eq!(
        read["silentRunners"],
        json!({"places": 3, "since": minute(3)}),
        "{read}"
    );
    assert_eq!(
        capacity(&f, "pool-b").await?["silentRunners"],
        json!({"places": 1, "since": minute(9)}),
        "each pool its own"
    );

    event(&f, "of-another-pool", ANSWERED, minute(10)).await?;
    assert_eq!(
        capacity(&f, "pool-b").await?["silentRunners"],
        json!({"places": 0, "since": null}),
        "GitHub answers again"
    );
    Ok(())
}

/// The list marks the runners the capacity answer counts, and no other.
#[tokio::test]
async fn the_runners_list_marks_the_silent_runners_that_hold_a_place_and_only_those() -> Result<()>
{
    let f = silent_runners_and_others().await?;
    let marked = |since: &str| (json!(true), json!(since));
    let unmarked = (json!(false), Value::Null);
    let mut expected = BTreeMap::from([
        (
            "marked-twice".to_owned(),
            marked("2027-01-15T08:05:00.000Z"),
        ),
        (
            "marked-again-after-an-answer".to_owned(),
            marked("2027-01-15T08:03:00.000Z"),
        ),
        (
            "being-released".to_owned(),
            marked("2027-01-15T08:04:00.000Z"),
        ),
        (
            "of-another-pool".to_owned(),
            marked("2027-01-15T08:09:00.000Z"),
        ),
    ]);
    // The one that is gone is not in the list at all.
    for name in [
        "released",
        "out-of-service",
        "busy",
        "answered",
        "only-late",
        "ordinary",
        "without-a-machine",
    ] {
        expected.insert(name.to_owned(), unmarked.clone());
    }
    assert_eq!(marks(&f).await?, expected);
    Ok(())
}

/// A count that can't be read is unknown, not 0, and the rest is still answered.
#[tokio::test]
async fn silent_runners_that_cannot_be_read_are_unknown() -> Result<()> {
    let f = fleet().await?;
    sql(
        &f,
        "ALTER TABLE runner_events RENAME TO out_of_reach;".to_owned(),
    )
    .await?;
    let read = capacity(&f, "fleet-pool").await?;
    assert_eq!(read.get("silentRunners"), Some(&Value::Null), "{read}");
    assert_eq!(read["maxCount"], 10, "{read}");
    Ok(())
}

/// Every row of the tables that say what runs where, and what machines are told to do.
async fn rows(f: &Fixture) -> Result<BTreeMap<&'static str, Vec<String>>> {
    let mut all = BTreeMap::new();
    for table in [
        "capacity_allocations",
        "fleet_hosts",
        "fleet_operations",
        "host_commands",
        "runner_events",
        "runner_pools",
        "runners",
        "workload_intents",
        "workload_placements",
    ] {
        let columns: Vec<String> = sqlx::query_scalar("SELECT name FROM pragma_table_info(?)")
            .bind(table)
            .fetch_all(&f.database)
            .await?;
        let row = columns
            .iter()
            .map(|column| format!("quote(\"{column}\")"))
            .collect::<Vec<_>>()
            .join("||','||");
        all.insert(
            table,
            sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                "SELECT {row} FROM {table} ORDER BY rowid"
            )))
            .fetch_all(&f.database)
            .await?,
        );
    }
    Ok(all)
}

/// Nothing stops or removes a runner for being silent: showing it writes nothing and tells no
/// machine anything.
#[tokio::test]
async fn showing_silent_runners_changes_no_row_and_sends_no_machine_a_command() -> Result<()> {
    let f = silent_runners_and_others().await?;
    let before = rows(&f).await?;
    for _ in 0..2 {
        assert_eq!(
            capacity(&f, "fleet-pool").await?["silentRunners"]["places"],
            3
        );
        assert_eq!(marks(&f).await?["marked-twice"].0, true);
    }
    let after = rows(&f).await?;
    assert_eq!(after, before);
    assert_eq!(after["host_commands"], Vec::<String>::new());
    Ok(())
}
