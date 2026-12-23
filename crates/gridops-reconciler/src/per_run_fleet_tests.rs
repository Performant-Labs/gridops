//! #409: the statement that records a fleet runner decides by itself whether
//! the run still needs one. The pass asks before it too, so only the statement
//! run on its own shows that two processes cannot both record the last runner.

use anyhow::Result;
use gridops_core::connect_database_path;
use sqlx::Row as _;

use super::INSERT_FLEET_RUNNER;

#[tokio::test]
async fn the_fleet_insert_records_no_runner_its_run_or_pool_cannot_have() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let database = connect_database_path(&directory.path().join("db.sqlite")).await?;
    sqlx::raw_sql(
        r#"INSERT INTO installations (id,account_id,account_login,account_type,target_type,repository_selection,created_at,updated_at)
             VALUES (1,1,'octo-org','Organization','Organization','all',1,1);
           INSERT INTO repositories (id,installation_id,owner,name,full_name,private,default_branch,html_url,last_synced_at,created_at,updated_at)
             VALUES (10,1,'octo-org','app','octo-org/app',0,'main','https://github.com/octo-org/app',1,1,1);
           INSERT INTO runner_pools (id,installation_id,name,scope,provider,providers,labels,image,max_count,created_at,updated_at)
             VALUES ('ci',1,'ci','organization','docker','["docker"]','["fast"]','runner:latest',9,1,1);
           INSERT INTO workflow_runs (id,repository_id,workflow_name,run_number,event,status,head_sha,html_url,github_created_at,github_updated_at,created_at,updated_at)
             VALUES (100,10,'CI',1,'push','queued','a','https://github.com/octo-org/app/actions/runs/100',1,1,1,1);
           INSERT INTO workflow_jobs (id,run_id,name,status,labels,html_url,created_at,updated_at)
             VALUES (1,100,'test','queued','["fast--run-100"]','https://github.com/octo-org/app/actions/runs/100/job/1',1,1);"#,
    )
    .execute(&database)
    .await?;

    let insert = async |id: &str| -> Result<u64> {
        Ok(sqlx::query(INSERT_FLEET_RUNNER)
            .bind(id)
            .bind("ci")
            .bind(None::<i64>)
            .bind(id)
            .bind("docker")
            .bind("github")
            .bind(None::<String>)
            .bind("linux")
            .bind("X64")
            .bind(true)
            .bind(1_i64)
            .bind("vm")
            .bind(1_i64)
            .bind(1_i64)
            .bind(100_i64)
            .bind("fast--run-100")
            .bind("ci")
            .execute(&database)
            .await?
            .rows_affected())
    };
    assert_eq!(insert("first").await?, 1);
    assert_eq!(insert("second").await?, 0, "the run has one waiting job");
    sqlx::raw_sql("DELETE FROM runners; UPDATE runner_pools SET state='deleting'")
        .execute(&database)
        .await?;
    assert_eq!(insert("third").await?, 0, "the pool is being deleted");

    let plan: Vec<String> = sqlx::query(sqlx::AssertSqlSafe(format!(
        "EXPLAIN QUERY PLAN {INSERT_FLEET_RUNNER}"
    )))
    .fetch_all(&database)
    .await?
    .iter()
    .map(|row| row.get("detail"))
    .collect();
    for table in ["waiting_job", "coming"] {
        assert!(
            plan.iter()
                .any(|step| step.starts_with(&format!("SEARCH {table} "))),
            "{table}: {plan:#?}"
        );
    }
    database.close().await;
    directory.close()?;
    Ok(())
}
