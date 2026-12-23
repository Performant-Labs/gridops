//! A pool's free places (#409) must count the placements nothing has proved
//! gone, and read them through the partial indexes of migration 0059: a plan
//! that walks the pool's deleted runners, or every placement, grows with the
//! history of a production database.
//!
//! On a real file opened by `connect_database_path`, with a long history of
//! deleted runners and statistics gathered over it.

use anyhow::Result;
use gridops_core::connect_database_path;
use sqlx::Row as _;

#[tokio::test]
async fn a_pools_free_places_are_counted_from_the_live_placement_indexes() -> Result<()> {
    let directory = tempfile::Builder::new()
        .prefix("gridops-per-run-places-")
        .tempdir()?;
    let pool = connect_database_path(&directory.path().join("db.sqlite")).await?;
    sqlx::raw_sql(
        "INSERT INTO installations (id,account_id,account_login,account_type,target_type,repository_selection,created_at,updated_at)
           VALUES (1,1,'octo-org','Organization','Organization','all',1,1);
         INSERT INTO runner_pools (id,installation_id,name,scope,image,labels,docker_image,created_at,updated_at)
           VALUES ('ci',1,'ci','organization','runner:latest','[]','runner:latest',1,1);
         WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<5000)
         INSERT INTO runners (id,pool_id,name,status,busy,created_at,updated_at,deleted_at)
           SELECT 'gone-'||i,'ci','gone-'||i,'deleted',0,i,i,i FROM n;
         ANALYZE;",
    )
    .execute(&pool)
    .await?;
    let statement = concat!(
        "EXPLAIN QUERY PLAN SELECT ",
        gridops_core::pool_places!("pool", "?2"),
        " FROM runner_pools pool WHERE pool.id=?1"
    );
    let steps = sqlx::query(statement)
        .fetch_all(&pool)
        .await?
        .iter()
        .map(|row| row.get::<String, _>("detail"))
        .collect::<Vec<_>>();
    for index in [
        "workload_placements_unsettled_idx",
        "capacity_allocations_held_idx",
    ] {
        assert!(
            steps.iter().any(|step| step.contains(index)),
            "no step reads {index}: {steps:#?}"
        );
    }
    assert!(
        !steps.iter().any(|step| step.starts_with("SCAN")
            && !step.contains("workload_placements_unsettled_idx")
            && !step.contains("capacity_allocations_held_idx")),
        "a table is scanned: {steps:#?}"
    );
    // An index bound by the pool alone holds all its runners ever.
    assert!(
        !steps
            .iter()
            .any(|step| step.starts_with("SEARCH held ") && step.ends_with("(pool_id=?)")),
        "the pool's history is walked: {steps:#?}"
    );
    pool.close().await;
    drop(directory);
    Ok(())
}
