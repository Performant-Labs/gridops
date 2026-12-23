//! A pool's room (#409, `pool_room!`) leaves out the places of runners nothing
//! has proved gone. It is read in every pass for every pool, so it must find
//! them through the partial indexes of migration 0059 and walk neither the
//! pool's runners of the past nor every placement.
//!
//! On a real file opened by `connect_database_path`, with a long history of
//! deleted runners over several pools, a few live ones, and statistics gathered
//! over it. (With one pool and one status `SQLite` rightly prefers a scan.)

use anyhow::Result;
use sqlx::Row as _;

#[tokio::test]
async fn a_pools_room_is_counted_without_walking_its_history() -> Result<()> {
    let directory = tempfile::Builder::new()
        .prefix("gridops-per-run-room-")
        .tempdir()?;
    let pool = crate::connect_database_path(&directory.path().join("db.sqlite")).await?;
    sqlx::raw_sql(
        "INSERT INTO installations (id,account_id,account_login,account_type,target_type,repository_selection,created_at,updated_at)
           VALUES (1,1,'octo-org','Organization','Organization','all',1,1);
         INSERT INTO runner_pools (id,installation_id,name,scope,image,labels,docker_image,created_at,updated_at)
           VALUES ('ci',1,'ci','organization','runner:latest','[]','runner:latest',1,1);
         WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<9)
         INSERT INTO runner_pools (id,installation_id,name,scope,image,labels,docker_image,created_at,updated_at)
           SELECT 'ci-'||i,1,'ci-'||i,'organization','runner:latest','[]','runner:latest',1,1 FROM n;
         WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<5000)
         INSERT INTO runners (id,pool_id,name,status,busy,created_at,updated_at,deleted_at)
           SELECT 'gone-'||i,CASE i%10 WHEN 0 THEN 'ci' ELSE 'ci-'||(i%10) END,'gone-'||i,'deleted',0,i,i,i FROM n;
         WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<30)
         INSERT INTO runners (id,pool_id,name,status,busy,created_at,updated_at)
           SELECT 'live-'||i,'ci','live-'||i,CASE i%3 WHEN 0 THEN 'busy' WHEN 1 THEN 'idle' ELSE 'online' END,i%3=0,i,i FROM n;
         ANALYZE;",
    )
    .execute(&pool)
    .await?;
    let mut wrong = Vec::new();
    for (purpose, statement) in [
        (
            "a run",
            concat!(
                "EXPLAIN QUERY PLAN SELECT ",
                pool_room!("pool", "1"),
                " FROM runner_pools pool WHERE pool.id=?"
            ),
        ),
        (
            "a plain job",
            concat!(
                "EXPLAIN QUERY PLAN SELECT ",
                pool_room!("pool", "0"),
                " FROM runner_pools pool WHERE pool.id=?"
            ),
        ),
    ] {
        let steps = sqlx::query(statement)
            .fetch_all(&pool)
            .await?
            .iter()
            .map(|row| row.get::<String, _>("detail"))
            .collect::<Vec<_>>();
        let through_live = [
            "workload_placements_unsettled_idx",
            "capacity_allocations_held_idx",
        ]
        .iter()
        .all(|index| steps.iter().any(|step| step.contains(index)));
        // The partial indexes hold only the few rows concerned; an index
        // bound by the pool alone holds all its runners ever. The open jobs are
        // read at most once for all the placements, not once for each.
        let jobs_read_again = steps.windows(2).any(|steps| {
            steps[1].starts_with("SCAN taken ") && !steps[0].starts_with("LIST SUBQUERY ")
        });
        let walks = steps.iter().any(|step| {
            (step.starts_with("SCAN")
                && ![
                    "workload_placements_unsettled_idx",
                    "capacity_allocations_held_idx",
                    "runners_target_run_idx",
                    "workflow_jobs_open_created_idx",
                ]
                .iter()
                .any(|index| step.contains(index)))
                || (step.starts_with("SEARCH runner ") && step.ends_with("(pool_id=?)"))
        });
        if !through_live || walks || jobs_read_again {
            wrong.push(format!("room for {purpose}: {steps:#?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    pool.close().await;
    drop(directory);
    Ok(())
}
