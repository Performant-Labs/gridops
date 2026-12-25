//! The queries that count each pool's runners. Nearly every runner row is a
//! deleted one, so each joins only the live ones, in the `ON` of its
//! `LEFT JOIN`: a pool with no live runner must stay in the answer.
//!
//! Mounted from `resources.rs`.

use anyhow::Result;
use sqlx::{Row, SqlitePool, sqlite::SqliteRow};

use super::{OVERVIEW_POOLS, OVERVIEW_RUNNER_METRICS, POOL_LIST, QUEUED_JOB_POOLS};
use crate::webhooks::QUEUE_CANDIDATE_POOLS;

/// `empty` never had a runner, `gone` has only deleted ones, `live` has one
/// busy and one deleted busy one.
const SEED: &str = r#"
    INSERT INTO installations (id,account_id,account_login,account_type,target_type,repository_selection,created_at,updated_at)
      VALUES (1,1,'one','Organization','Organization','all',1,1);
    INSERT INTO repositories (id,installation_id,owner,name,full_name,private,default_branch,html_url,last_synced_at,created_at,updated_at)
      VALUES (10,1,'one','app','one/app',0,'main','https://example.test/one/app',1,1,1);
    INSERT INTO users (id,github_id,login,role,access_token,last_login_at,created_at,updated_at)
      VALUES ('viewer',7,'viewer','member','',1,1,1);
    INSERT INTO user_installations (user_id,installation_id,permission,created_at) VALUES ('viewer',1,'read',1);
    INSERT INTO runner_pools (id,installation_id,repository_id,name,scope,labels,image,desired_count,max_count,queue_scale_factor,autoscaling_enabled,created_at,updated_at)
      VALUES ('empty',1,10,'empty','repository','[]','runner:latest',0,10,1,1,1,1),
             ('gone',1,10,'gone','repository','[]','runner:latest',0,10,1,1,2,2),
             ('live',1,10,'live','repository','[]','runner:latest',0,10,1,1,3,3);
    INSERT OR IGNORE INTO runner_pool_installations (pool_id,installation_id) VALUES ('empty',1),('gone',1),('live',1);
    INSERT INTO runners (id,pool_id,name,status,busy,created_at,updated_at,deleted_at) VALUES
      ('a','gone','a','deleted',0,1,1,1),
      ('b','live','b','busy',1,1,1,NULL),
      ('c','live','c','busy',1,1,1,1);
"#;

async fn database() -> Result<(SqlitePool, tempfile::TempDir)> {
    let temp = tempfile::Builder::new()
        .prefix("gridops-pool-query-")
        .tempdir()?;
    let database = gridops_core::connect_database_path(&temp.path().join("db.sqlite")).await?;
    sqlx::raw_sql(SEED).execute(&database).await?;
    Ok((database, temp))
}

fn counts(rows: &[SqliteRow], columns: [&str; 2]) -> Vec<(String, i64, i64)> {
    let mut counts: Vec<_> = rows
        .iter()
        .map(|row| {
            (
                row.get("id"),
                row.get(columns[0]),
                row.get::<i64, _>(columns[1]),
            )
        })
        .collect();
    counts.sort();
    counts
}

fn expected(live: (i64, i64)) -> Vec<(String, i64, i64)> {
    vec![
        ("empty".to_owned(), 0, 0),
        ("gone".to_owned(), 0, 0),
        ("live".to_owned(), live.0, live.1),
    ]
}

#[tokio::test]
async fn a_pool_with_no_live_runner_stays_and_counts_none() -> Result<()> {
    let (database, _temp) = database().await?;

    let rows = sqlx::query(POOL_LIST)
        .bind("viewer")
        .bind("viewer")
        .bind(50)
        .bind(0)
        .fetch_all(&database)
        .await?;
    assert_eq!(
        counts(&rows, ["total_runners", "busy_runners"]),
        expected((1, 1))
    );

    let rows = sqlx::query(OVERVIEW_POOLS)
        .bind("viewer")
        .fetch_all(&database)
        .await?;
    assert_eq!(counts(&rows, ["online", "busy"]), expected((1, 1)));

    let rows = sqlx::query(QUEUED_JOB_POOLS)
        .bind(10)
        .bind(10)
        .bind(1)
        .bind("viewer")
        .fetch_all(&database)
        .await?;
    assert_eq!(
        counts(&rows, ["active_runners", "busy_runners"]),
        expected((1, 1))
    );

    let rows = sqlx::query(QUEUE_CANDIDATE_POOLS)
        .bind(10)
        .fetch_all(&database)
        .await?;
    assert_eq!(
        counts(&rows, ["busy_count", "busy_count"]),
        expected((1, 1))
    );

    let row = sqlx::query(OVERVIEW_RUNNER_METRICS)
        .bind("viewer")
        .bind(0)
        .bind("viewer")
        .bind(0)
        .bind("viewer")
        .fetch_one(&database)
        .await?;
    assert_eq!(
        (row.get::<i64, _>("runners"), row.get::<i64, _>("busy")),
        (1, 1)
    );
    Ok(())
}

#[tokio::test]
async fn every_pool_count_reads_only_live_runners() -> Result<()> {
    let (database, _temp) = database().await?;
    for (name, statement) in [
        ("POOL_LIST", POOL_LIST),
        ("OVERVIEW_POOLS", OVERVIEW_POOLS),
        ("OVERVIEW_RUNNER_METRICS", OVERVIEW_RUNNER_METRICS),
        ("QUEUED_JOB_POOLS", QUEUED_JOB_POOLS),
        ("QUEUE_CANDIDATE_POOLS", QUEUE_CANDIDATE_POOLS),
    ] {
        let plan: Vec<String> = sqlx::query(sqlx::AssertSqlSafe(format!(
            "EXPLAIN QUERY PLAN {statement}"
        )))
        .fetch_all(&database)
        .await?
        .iter()
        .map(|row| row.get("detail"))
        .collect();
        assert!(
            plan.iter()
                .any(|step| step.contains("INDEX runners_live_pool_idx (pool_id=?)")),
            "{name}: {plan:?}"
        );
    }
    Ok(())
}
