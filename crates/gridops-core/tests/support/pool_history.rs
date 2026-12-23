//! A machine's fleet history as deleting a runner pool meets it (#402):
//! finished placements with their commands, attempts, results, events,
//! allocations and runners, for one or more pools that ran on one host.
//! Shared by this crate's `pool_delete` tests and `gridops-api`'s HTTP tests.

use anyhow::Result;
use sqlx::SqlitePool;

pub const HOST: &str = "history-host";
const BACKEND: &str = "history-backend";
const DOMAIN: &str = "history-domain";
const TARGET: &str = "history-target";
/// Numbers a statement's rows from 1 to `?2`; every id starts with the pool's.
const N: &str = "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<?2)";

/// The tables that hold a pool's history, each with the rows of pool `?1`.
/// Every one of them must be empty for a pool once it is deleted.
pub const POOL_ROWS: [(&str, &str); 14] = [
    (
        "host_command_attempts",
        "SELECT COUNT(*) FROM host_command_attempts WHERE command_id LIKE ?1 || '-%'",
    ),
    (
        "host_command_results",
        "SELECT COUNT(*) FROM host_command_results WHERE command_id LIKE ?1 || '-%'",
    ),
    (
        "host_commands",
        "SELECT COUNT(*) FROM host_commands WHERE placement_id LIKE ?1 || '-%'",
    ),
    (
        "fleet_events",
        "SELECT COUNT(*) FROM fleet_events WHERE placement_id LIKE ?1 || '-%'",
    ),
    (
        "fleet_bootstrap_material",
        "SELECT COUNT(*) FROM fleet_bootstrap_material WHERE placement_id LIKE ?1 || '-%'",
    ),
    (
        "capacity_allocations",
        "SELECT COUNT(*) FROM capacity_allocations WHERE placement_id LIKE ?1 || '-%'",
    ),
    (
        "adoption_operations",
        "SELECT COUNT(*) FROM adoption_operations WHERE profile_id = ?1 || '-profile'",
    ),
    (
        "workload_placements",
        "SELECT COUNT(*) FROM workload_placements WHERE id LIKE ?1 || '-%'",
    ),
    (
        "workload_intents",
        "SELECT COUNT(*) FROM workload_intents WHERE pool_id = ?1",
    ),
    (
        "pool_execution_profiles",
        "SELECT COUNT(*) FROM pool_execution_profiles WHERE pool_id = ?1",
    ),
    ("runners", "SELECT COUNT(*) FROM runners WHERE pool_id = ?1"),
    (
        "runner_events",
        "SELECT COUNT(*) FROM runner_events WHERE pool_id = ?1",
    ),
    (
        "capacity_samples",
        "SELECT COUNT(*) FROM capacity_samples WHERE pool_id = ?1",
    ),
    (
        "runner_pools",
        "SELECT COUNT(*) FROM runner_pools WHERE id = ?1",
    ),
];

/// How many rows each of [`POOL_ROWS`] holds for `pool_id`.
pub async fn pool_rows(db: &SqlitePool, pool_id: &str) -> Result<Vec<(&'static str, i64)>> {
    let mut rows = Vec::new();
    for (table, count) in POOL_ROWS {
        let count = sqlx::query_scalar(count)
            .bind(pool_id)
            .fetch_one(db)
            .await?;
        rows.push((table, count));
    }
    Ok(rows)
}

/// The installation (42), its repository, and one approved machine that
/// every pool's placements ran on. `OR IGNORE`: a fixture may have its own
/// installation 42.
pub async fn seed_host(db: &SqlitePool) -> Result<()> {
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "INSERT OR IGNORE INTO users (id,github_id,login,access_token,last_login_at,created_at,updated_at)
           VALUES ('history-user',4242,'history-user','',1,1,1);
         INSERT OR IGNORE INTO installations (id,account_id,account_login,account_type,target_type,repository_selection,created_at,updated_at)
           VALUES (42,42,'fixture','Organization','Organization','selected',1,1);
         INSERT INTO repositories (id,installation_id,owner,name,full_name,private,default_branch,html_url,last_synced_at,created_at,updated_at)
           VALUES (420,42,'fixture','history','fixture/history',1,'main','https://example.invalid/history',1,1,1);
         INSERT INTO fleet_hosts (id,name,host_os,architecture,enrollment_state,lifecycle_state,integrity_state,created_at,updated_at)
           VALUES ('{HOST}','history','linux','x64','approved','active','verified',1,1);
         INSERT INTO host_resource_domains (id,host_id,parent_domain_id,name,cpu_millis,memory_mib,disk_bytes)
           VALUES ('{DOMAIN}','{HOST}',NULL,'Physical',4000,8192,107374182400);
         INSERT INTO host_backends (id,host_id,domain_id,runtime_kind,execution_os,architecture,readiness,enabled,created_at,updated_at)
           VALUES ('{BACKEND}','{HOST}','{DOMAIN}','docker','linux','x64','ready',1,1,1);
         INSERT INTO fleet_ci_targets (id,kind,canonical_key,installation_id,repository_id)
           VALUES ('{TARGET}','github_repository','github:42:420',42,420);"
    )))
    .execute(db)
    .await?;
    Ok(())
}

/// Host-wide history that belongs to no pool: `rows` machine events and as
/// many host commands on [`HOST`].
pub async fn seed_host_history(db: &SqlitePool, rows: i64) -> Result<()> {
    sqlx::query(
        "INSERT INTO fleet_events (id,host_id,kind,created_at)
         WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<?1)
         SELECT 'host-event-' || i,?2,'fleet.host.note',i FROM n",
    )
    .bind(rows)
    .bind(HOST)
    .execute(db)
    .await?;
    sqlx::query(
        "INSERT INTO fleet_operations (id,kind,principal_kind,principal_scope,idempotency_key,request_hash,status,created_at,updated_at)
         VALUES ('host-op','upgrade_agent','reconciler','history','host-op','hash','succeeded',1,1)",
    )
    .execute(db)
    .await?;
    sqlx::query(
        "INSERT INTO host_commands (id,operation_id,scope,host_id,host_epoch,kind,state,protocol_version,request_hash,payload_json,expected_revision,issued_at,deadline_at,idempotency_key)
         WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<?1)
         SELECT 'host-command-' || i,'host-op','host',?2,1,'inspect','succeeded',1,'hash','{}',1,i,i+1,'host-command-' || i FROM n",
    )
    .bind(rows)
    .bind(HOST)
    .execute(db)
    .await?;
    Ok(())
}

/// The size of a pool's history: per placement one runner (with one event),
/// intent, allocation, two commands (with an attempt and a result each) and
/// two fleet events. A pool also has some rows of its own, whatever its
/// placements.
#[derive(Clone, Copy)]
pub struct History {
    pub placements: i64,
    /// Events of the pool itself, and as many capacity samples.
    pub pool_events: i64,
    /// More fleet events of the pool's first placement alone.
    pub first_placement_events: i64,
}

/// A pool that ran `history` on [`HOST`] and has nothing live: every
/// placement is cleaned, proven gone, and its allocation released. The pool
/// is as a delete request leaves it, paused and `deleting`, when `deleting`.
pub async fn seed_pool(
    db: &SqlitePool,
    pool_id: &str,
    history: History,
    deleting: bool,
) -> Result<()> {
    let (paused, state) = if deleting {
        (1, "deleting")
    } else {
        (0, "active")
    };
    let one = [
        format!(
            "INSERT INTO runner_pools (id,installation_id,repository_id,name,scope,labels,image,paused,state,desired_count,created_at,updated_at)
               VALUES (?1,42,420,?1,'repository','[]','runner:fixture',{paused},'{state}',0,1,1)"
        ),
        "INSERT INTO runner_pool_repositories (pool_id,repository_id,created_at) VALUES (?1,420,1)".into(),
        "INSERT INTO pool_execution_profiles (id,pool_id,name,enabled,runtime_kind,execution_os,architecture,mode,image,cpu_millis,memory_mib,disk_bytes,created_at,updated_at)
           VALUES (?1 || '-profile',?1,'Docker',1,'docker','linux','x64','ephemeral','runner:fixture',1000,1024,0,1,1)".into(),
        format!("INSERT INTO profile_ci_targets (profile_id,target_id) VALUES (?1 || '-profile','{TARGET}')"),
        format!("INSERT INTO profile_host_selectors (profile_id,kind,host_id) VALUES (?1 || '-profile','host','{HOST}')"),
    ];
    let mut tx = db.begin().await?;
    for statement in one {
        sqlx::query(sqlx::AssertSqlSafe(statement))
            .bind(pool_id)
            .execute(&mut *tx)
            .await?;
    }
    let per_placement = [
        "INSERT INTO runners (id,pool_id,name,status,deleted_at,created_at,updated_at)
           {N} SELECT ?1 || '-runner-' || i,?1,?1 || '-' || i,'deleted',2,1,1 FROM n",
        "INSERT INTO runner_events (id,runner_id,pool_id,event,message,created_at)
           {N} SELECT ?1 || '-runner-event-' || i,?1 || '-runner-' || i,?1,'Runner deleted','fixture',i FROM n",
        "INSERT INTO fleet_operations (id,kind,principal_kind,principal_scope,idempotency_key,request_hash,status,created_at,updated_at)
           {N} SELECT ?1 || '-op-' || i,'submit_workload','autoscaler',?1,?1 || '-op-' || i,'hash','succeeded',1,1 FROM n",
        "INSERT INTO workload_intents (id,workload_id,generation,kind,pool_id,profile_id,target_id,expected_profile_revision,status,created_at,updated_at)
           {N} SELECT ?1 || '-op-' || i,?1 || '-workload-' || i,1,'ci_runner',?1,?1 || '-profile','{TARGET}',1,'admitted',1,1 FROM n",
        "INSERT INTO workload_placements (id,intent_id,workload_id,generation,host_id,backend_id,host_epoch,profile_revision,target_id,config_snapshot_json,cpu_millis,memory_mib,disk_bytes,state,runner_id,created_at,updated_at,local_absence_proven_at,delayed_starts_excluded_at)
           {N} SELECT ?1 || '-placement-' || i,?1 || '-op-' || i,?1 || '-workload-' || i,1,'{HOST}','{BACKEND}',1,1,'{TARGET}','{}',1000,1024,0,'cleaned',?1 || '-runner-' || i,1,2,2,2 FROM n",
        "INSERT INTO capacity_allocations (id,placement_id,host_id,backend_id,host_epoch,domain_id,policy_revision,cpu_millis,memory_mib,disk_bytes,state,released_at,created_at,updated_at)
           {N} SELECT ?1 || '-allocation-' || i,?1 || '-placement-' || i,'{HOST}','{BACKEND}',1,'{DOMAIN}',1,1000,1024,0,'released',2,1,2 FROM n",
        "INSERT INTO host_commands (id,operation_id,scope,placement_id,host_id,backend_id,host_epoch,generation,kind,state,protocol_version,request_hash,payload_json,expected_revision,issued_at,deadline_at,idempotency_key)
           {N} SELECT ?1 || '-' || k.column1 || '-' || i,?1 || '-op-' || i,'placement',?1 || '-placement-' || i,'{HOST}','{BACKEND}',1,1,k.column1,'succeeded',1,'hash','{}',1,i,i+1,?1 || '-' || k.column1 || '-' || i
             FROM n JOIN (VALUES ('start_runner'),('cleanup')) k",
        "INSERT INTO host_command_attempts (command_id,attempt,state,recorded_at)
           {N} SELECT ?1 || '-' || k.column1 || '-' || i,1,'succeeded',1 FROM n JOIN (VALUES ('start_runner'),('cleanup')) k",
        "INSERT INTO host_command_results (id,command_id,result_hash,disposition,result_json,received_at)
           {N} SELECT ?1 || '-result-' || k.column1 || '-' || i,?1 || '-' || k.column1 || '-' || i,'hash','applied','{}',1
             FROM n JOIN (VALUES ('start_runner'),('cleanup')) k",
        "INSERT INTO fleet_events (id,host_id,placement_id,target_id,kind,created_at)
           {N} SELECT ?1 || '-event-' || k.column1 || '-' || i,'{HOST}',?1 || '-placement-' || i,'{TARGET}',k.column1,i
             FROM n JOIN (VALUES ('fleet.placement.started'),('fleet.placement.ended')) k",
    ];
    for statement in per_placement {
        run(&mut tx, statement, pool_id, history.placements).await?;
    }
    let of_the_pool = [
        "INSERT INTO runner_events (id,pool_id,event,message,created_at)
           {N} SELECT ?1 || '-pool-event-' || i,?1,'Pool scaled','fixture',i FROM n",
        "INSERT INTO capacity_samples (id,installation_id,pool_id,recorded_at)
           {N} SELECT ?1 || '-sample-' || i,42,?1,i FROM n",
    ];
    for statement in of_the_pool {
        run(&mut tx, statement, pool_id, history.pool_events).await?;
    }
    run(
        &mut tx,
        "INSERT INTO fleet_events (id,host_id,placement_id,target_id,kind,created_at)
           {N} SELECT ?1 || '-busy-' || i,'{HOST}',?1 || '-placement-1','{TARGET}','fleet.placement.note',i FROM n WHERE ?2>0",
        pool_id,
        history.first_placement_events,
    )
    .await?;
    // One each of the rows few pools have: a runner's bootstrap material, and
    // the adoption of a runner that another tool had registered.
    let few = [
        format!("INSERT INTO fleet_bootstrap_material (reference,placement_id,host_id,created_at,expires_at,erased_at)
           VALUES (?1 || '-material',?1 || '-placement-1','{HOST}',1,2,2)"),
        format!("INSERT INTO external_runner_observations (id,target_id,host_id,upstream_id,source,confidence,freshness,owner_kind,observed_at,updated_at)
           VALUES (?1 || '-observation','{TARGET}','{HOST}',?1,'upstream','proven','fresh','external',1,1)"),
        "INSERT INTO fleet_operations (id,kind,principal_kind,principal_scope,idempotency_key,request_hash,status,created_at,updated_at)
           VALUES (?1 || '-adoption','adopt_runner','reconciler',?1,?1 || '-adoption','hash','succeeded',1,1)".into(),
        "INSERT INTO adoption_operations (id,observation_id,profile_id,requested_by,state,replacement_placement_id,created_at,updated_at)
           VALUES (?1 || '-adoption',?1 || '-observation',?1 || '-profile','history-user','succeeded',?1 || '-placement-1',1,1)".into(),
    ];
    for statement in few {
        sqlx::query(sqlx::AssertSqlSafe(statement))
            .bind(pool_id)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Runs one seeding statement for `count` numbered rows of `pool_id`.
async fn run(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    statement: &str,
    pool_id: &str,
    count: i64,
) -> Result<()> {
    let statement = statement
        .replace("{N}", N)
        .replace("{HOST}", HOST)
        .replace("{BACKEND}", BACKEND)
        .replace("{DOMAIN}", DOMAIN)
        .replace("{TARGET}", TARGET);
    sqlx::query(sqlx::AssertSqlSafe(statement))
        .bind(pool_id)
        .bind(count)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// The placement [`seed_live_workload`] adds to `pool_id`.
pub fn live_placement(pool_id: &str) -> String {
    format!("{pool_id}-live")
}

/// A workload of `pool_id` that is running on [`HOST`], with its capacity
/// held, added in one transaction as admission adds one.
pub async fn seed_live_workload(db: &SqlitePool, pool_id: &str) -> Result<()> {
    let mut tx = db.begin_with("BEGIN IMMEDIATE").await?;
    for statement in [
        "INSERT INTO fleet_operations (id,kind,principal_kind,principal_scope,idempotency_key,request_hash,status,created_at,updated_at)
           VALUES (?1 || '-live-op','submit_workload','autoscaler',?1,?1 || '-live-op','hash','succeeded',3,3)".to_owned(),
        format!("INSERT INTO workload_intents (id,workload_id,generation,kind,pool_id,profile_id,target_id,expected_profile_revision,status,created_at,updated_at)
           VALUES (?1 || '-live-op',?1 || '-live-workload',1,'ci_runner',?1,?1 || '-profile','{TARGET}',1,'admitted',3,3)"),
        format!("INSERT INTO workload_placements (id,intent_id,workload_id,generation,host_id,backend_id,host_epoch,profile_revision,target_id,config_snapshot_json,cpu_millis,memory_mib,disk_bytes,state,created_at,updated_at)
           VALUES (?1 || '-live',?1 || '-live-op',?1 || '-live-workload',1,'{HOST}','{BACKEND}',1,1,'{TARGET}','{{}}',1000,1024,0,'running',3,3)"),
        format!("INSERT INTO capacity_allocations (id,placement_id,host_id,backend_id,host_epoch,domain_id,policy_revision,cpu_millis,memory_mib,disk_bytes,state,created_at,updated_at)
           VALUES (?1 || '-live-allocation',?1 || '-live','{HOST}','{BACKEND}',1,'{DOMAIN}',1,1000,1024,0,'committed',3,3)"),
    ] {
        sqlx::query(sqlx::AssertSqlSafe(statement))
            .bind(pool_id)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}
