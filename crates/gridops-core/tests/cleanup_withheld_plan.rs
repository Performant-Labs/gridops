//! A placement's cleanup is withheld while an open job names its runner
//! (#421). The check is made by `issue_command` for every cleanup, in its
//! write transaction, and reads `workflow_jobs`, which is about 10 GB in
//! production. Its plan must name the partial index of the open jobs whatever
//! statistics the database holds, and never walk the table.
//!
//! On real files opened by `connect_database_path`, once with no statistics
//! and once with statistics that look like production's (a huge table, a few
//! open jobs).

use anyhow::Result;
use gridops_core::{connect_database_path, fleet::placement::OPEN_JOB_NAMES_PLACEMENT_RUNNER};
use sqlx::{Row as _, SqlitePool};

async fn check_plan(pool: &SqlitePool, when: &str) -> Result<()> {
    let steps: Vec<String> = sqlx::query(sqlx::AssertSqlSafe(format!(
        "EXPLAIN QUERY PLAN {OPEN_JOB_NAMES_PLACEMENT_RUNNER}"
    )))
    .bind("placement")
    .fetch_all(pool)
    .await?
    .iter()
    .map(|row| row.get::<String, _>("detail"))
    .collect();
    let on_jobs: Vec<&String> = steps
        .iter()
        .filter(|step| step.contains(" taken ") || step.ends_with(" taken"))
        .collect();
    assert!(
        !on_jobs.is_empty()
            && on_jobs
                .iter()
                .all(|step| step.contains("workflow_jobs_open_created_idx")),
        "the jobs are read through the open index ({when}): {steps:#?}"
    );
    assert!(
        steps
            .iter()
            .any(|step| step.contains("runner_events_runner_idx")),
        "an operator's delete is found through the runner's events ({when}): {steps:#?}"
    );
    // The placement and its runner are found by their keys.
    assert!(
        steps
            .iter()
            // The statement aliases its tables `p` and `runner`, and a plan
            // names the alias.
            .all(|step| !step.starts_with("SCAN p") && !step.starts_with("SCAN runner")),
        "the placement and runner are searched, not scanned ({when}): {steps:#?}"
    );
    Ok(())
}

#[tokio::test]
async fn the_cleanup_gate_reads_only_the_open_jobs_whatever_the_statistics() -> Result<()> {
    let directory = tempfile::Builder::new()
        .prefix("gridops-cleanup-withheld-plan-")
        .tempdir()?;
    let path = directory.path().join("db.sqlite");
    let pool = connect_database_path(&path).await?;
    check_plan(&pool, "no statistics").await?;

    // Ten million jobs, runner ids nearly unique, and an open-job index
    // gathered while a backlog was open, so it looks as big as the table.
    sqlx::raw_sql(
        "ANALYZE;
         DELETE FROM sqlite_stat1 WHERE tbl IN ('workflow_jobs','workload_placements','runners');
         INSERT INTO sqlite_stat1 (tbl,idx,stat) VALUES
           ('workflow_jobs','workflow_jobs_run_status_idx','10000000 4 3'),
           ('workflow_jobs','workflow_jobs_runner_idx','10000000 1'),
           ('workflow_jobs','workflow_jobs_open_created_idx','9000000 1 1'),
           ('workflow_jobs','workflow_jobs_completed_idx','10000000 1'),
           ('runners','runners_pool_idx','900000 300');",
    )
    .execute(&pool)
    .await?;
    pool.close().await;
    // Statistics are read when a connection opens.
    let pool = connect_database_path(&path).await?;
    check_plan(&pool, "production-like statistics").await?;
    pool.close().await;
    drop(directory);
    Ok(())
}
