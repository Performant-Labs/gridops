//! What a pool save reads to refuse per-run runners on a pool with a
//! persistent mode (`PER_RUN_MODES`, #420) runs inside its write transaction,
//! so it must find the one pool's platforms by index, however many platforms
//! other pools have and this one had.

use anyhow::Result;
use gridops_core::{
    PerRunModes, connect_database_path,
    fleet::targets::{PER_RUN_MODES, per_run_modes},
};
use sqlx::{Row as _, SqlitePool};

async fn check_plan(pool: &SqlitePool, when: &str) -> Result<()> {
    let steps = sqlx::query(sqlx::AssertSqlSafe(format!(
        "EXPLAIN QUERY PLAN {PER_RUN_MODES}"
    )))
    .fetch_all(pool)
    .await?
    .iter()
    .map(|row| row.get::<String, _>("detail"))
    .collect::<Vec<_>>();
    assert!(
        steps
            .iter()
            .all(|step| !step.starts_with("SCAN pool") && !step.starts_with("SCAN platform"))
            && steps.iter().any(|step| {
                step.contains("SEARCH platform")
                    && step.contains("pool_execution_profiles_pool_idx (pool_id=? AND enabled=?)")
            }),
        "{when}: {steps:#?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_save_finds_the_pools_platforms_by_index_on_a_large_table() -> Result<()> {
    let directory = tempfile::Builder::new()
        .prefix("gridops-per-run-modes-")
        .tempdir()?;
    let path = directory.path().join("db.sqlite");
    let pool = connect_database_path(&path).await?;
    check_plan(&pool, "empty, no statistics").await?;

    // 200 pools with 1000 platforms each, all but one of them archived, as
    // saves leave them. Every archived one was persistent, and so is the
    // current one of the last pool.
    sqlx::raw_sql(
        "INSERT INTO installations (id,account_id,account_login,account_type,target_type,repository_selection,created_at,updated_at)
           VALUES (1,1,'octo-org','Organization','Organization','all',1,1);
         WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<200)
         INSERT INTO runner_pools (id,installation_id,name,scope,labels,image,per_run_runners,created_at,updated_at)
           SELECT 'pool-'||i,1,'pool-'||i,'organization','[]','runner:fixture',1,1,1 FROM n;
         WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i+1 FROM n WHERE i<199999)
         INSERT INTO pool_execution_profiles
           (id,pool_id,name,enabled,runtime_kind,execution_os,architecture,mode,image,cpu_millis,memory_mib,disk_bytes,created_at,updated_at,archived_at)
           SELECT 'platform-'||i,'pool-'||(i/1000+1),'linux',i%1000=0,'docker','linux','x64',
                  CASE WHEN i%1000=0 AND i<199000 THEN 'ephemeral' ELSE 'persistent' END,
                  'runner:fixture',1000,1024,0,1,1,CASE WHEN i%1000=0 THEN NULL ELSE 1 END FROM n;",
    )
    .execute(&pool)
    .await?;
    check_plan(&pool, "large, no statistics").await?;
    sqlx::raw_sql("ANALYZE").execute(&pool).await?;
    pool.close().await;
    // Statistics are read when a connection opens.
    let pool = connect_database_path(&path).await?;
    check_plan(&pool, "large, with statistics").await?;

    let modes = |platforms_persistent| PerRunModes {
        per_run: true,
        pool_persistent: false,
        platforms_persistent,
    };
    assert_eq!(per_run_modes(&pool, "pool-1").await?, modes(false));
    assert_eq!(per_run_modes(&pool, "pool-200").await?, modes(true));
    assert_eq!(per_run_modes(&pool, "none").await?, PerRunModes::default());
    pool.close().await;
    drop(directory);
    Ok(())
}
