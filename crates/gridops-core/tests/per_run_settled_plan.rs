//! The check that a runner is idle for certain (`runner_is_settled_idle!`,
//! #409) reads `workflow_jobs`, which is about 10 GB in production. Its plan
//! must not depend on the table statistics a database happens to hold: a plain
//! runner's check names the partial index of the open jobs, and a runner
//! registered for one run is found by the run's index.
//!
//! On real files opened by `connect_database_path`, once with no statistics
//! and once with statistics that look like production's (a huge table, a few
//! open jobs).

use anyhow::Result;
use gridops_core::{
    connect_database_path,
    per_run::{CLAIM_SETTLED_RUNNER, SETTLED_RUN_RUNNERS, SETTLED_RUNNERS},
};
use sqlx::{Row as _, SqlitePool};

/// The steps of the plan of `statement` that read `workflow_jobs` as `taken`.
async fn steps_on_taken(pool: &SqlitePool, statement: &str) -> Result<Vec<String>> {
    Ok(sqlx::query(sqlx::AssertSqlSafe(format!(
        "EXPLAIN QUERY PLAN {statement}"
    )))
    .fetch_all(pool)
    .await?
    .iter()
    .map(|row| row.get::<String, _>("detail"))
    .filter(|step| step.contains(" taken ") || step.ends_with(" taken"))
    .collect())
}

/// Every statement that uses the check, with the way it must read the jobs.
async fn check_plans(pool: &SqlitePool, when: &str) -> Result<()> {
    let mut wrong = Vec::new();
    for (name, statement, by_run) in [
        ("SETTLED_RUNNERS", SETTLED_RUNNERS, false),
        ("CLAIM_SETTLED_RUNNER", CLAIM_SETTLED_RUNNER, false),
        ("SETTLED_RUN_RUNNERS", SETTLED_RUN_RUNNERS, true),
    ] {
        let steps = steps_on_taken(pool, statement).await?;
        let right = !steps.is_empty()
            && steps.iter().all(|step| {
                if by_run {
                    // Found by the run, never walked.
                    step.starts_with("SEARCH taken ")
                        && !step.contains("workflow_jobs_open_created_idx")
                } else {
                    // Only the open jobs are read, however many are finished.
                    step.contains("workflow_jobs_open_created_idx")
                }
            });
        if !right {
            wrong.push(format!("{name} ({when}): {steps:#?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    Ok(())
}

#[tokio::test]
async fn no_statement_of_the_idle_check_scans_workflow_jobs_but_through_the_open_index()
-> Result<()> {
    let directory = tempfile::Builder::new()
        .prefix("gridops-per-run-plan-")
        .tempdir()?;
    let path = directory.path().join("db.sqlite");
    let pool = connect_database_path(&path).await?;
    check_plans(&pool, "no statistics").await?;

    // What production's own statistics could say: ten million jobs, each
    // runner id nearly unique, and an open-job index that was gathered while a
    // backlog was open, so it looks as big as the table. Without the index
    // named, SQLite then scans the whole table (verified on the old macro).
    sqlx::raw_sql(
        "ANALYZE;
         DELETE FROM sqlite_stat1 WHERE tbl='workflow_jobs';
         INSERT INTO sqlite_stat1 (tbl,idx,stat) VALUES
           ('workflow_jobs','workflow_jobs_run_status_idx','10000000 4 3'),
           ('workflow_jobs','workflow_jobs_runner_idx','10000000 1'),
           ('workflow_jobs','workflow_jobs_open_created_idx','9000000 1 1'),
           ('workflow_jobs','workflow_jobs_completed_idx','10000000 1'),
           ('runners','runners_pool_idx','900 300');",
    )
    .execute(&pool)
    .await?;
    pool.close().await;
    // Statistics are read when a connection opens.
    let pool = connect_database_path(&path).await?;
    check_plans(&pool, "production-like statistics").await?;
    pool.close().await;
    drop(directory);
    Ok(())
}
