//! What it costs to put a run's request before those behind it (#437), and which
//! machines count for a run in a pool of repositories. The order itself is checked
//! in whole passes, in the reconciler's `per_run_runner_tests::repositories`.

use super::super::QUEUED_SCAN;
use super::*;
use crate::fleet::targets::{repository_granted, repository_served_now};

/// The scan without its look at the runs' requests, as it was before.
fn scan_before() -> Result<String> {
    let start = QUEUED_SCAN
        .find(" AND NOT EXISTS (\n                      SELECT 1 FROM workload_intents ahead")
        .ok_or_else(|| anyhow::anyhow!("the scan looks at no request ahead"))?;
    let end = QUEUED_SCAN[start..]
        .find(" THEN 0 ELSE 1 END")
        .ok_or_else(|| anyhow::anyhow!("the scan has no priority"))?;
    Ok(format!(
        "{}{}",
        &QUEUED_SCAN[..start],
        &QUEUED_SCAN[start + end..]
    ))
}

/// 140,000 jobs of 35,000 runs that are over, 300 that wait in 60 runs, and 200
/// requests of two pools that wait, 20 of them for runs. `runs` says whether those are
/// runs' requests.
async fn large(database: &Database, runs: bool) -> Result<()> {
    let old = now_millis() - 3 * 24 * 60 * 60_000;
    let now = now_millis();
    let mut connection = database.pool.acquire().await?;
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "PRAGMA foreign_keys=OFF;
         WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<35060)
         INSERT INTO workflow_runs (id,repository_id,workflow_name,run_number,event,status,head_sha,html_url,github_created_at,github_updated_at,created_at,updated_at)
           SELECT 100000+i,10+i%2,'CI',i,'push',CASE WHEN i>35000 THEN 'in_progress' ELSE 'completed' END,'abc','https://example.invalid/run',{old},{old},{old},{old} FROM n;
         WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<140000)
         INSERT INTO workflow_jobs (id,run_id,name,status,conclusion,labels,html_url,created_at,updated_at)
           SELECT 1000000+i,100001+i%35000,'job-'||i,'completed','success','[\"linux\"]','https://example.invalid/job',{old},{old} FROM n;
         WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<300)
         INSERT INTO workflow_jobs (id,run_id,name,status,labels,html_url,created_at,updated_at)
           SELECT 2000000+i,135001+i%60,'job-'||i,'queued','[\"linux\"]','https://example.invalid/job',{old},{now} FROM n;
         WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<200)
         INSERT INTO runners (id,pool_id,name,status,target_run_id,created_at,updated_at)
           SELECT 'waits-'||i,'pool-'||(i%2),'waits-'||i,'starting',CASE WHEN {runs} AND i%10=0 THEN 135000+i END,{now},{now} FROM n;
         WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<200)
         INSERT INTO workload_intents (id,workload_id,generation,kind,pool_id,profile_id,target_id,expected_profile_revision,created_at,updated_at)
           SELECT 'intent-'||i,'waits-'||i,1,'ci_runner','pool-'||(i%2),'platform-'||(i%2),'{TARGET}',1,{now}+i,{now} FROM n;
         PRAGMA foreign_keys=ON;"
    )))
    .execute(&mut *connection)
    .await?;
    Ok(())
}

/// The look at the runs' requests finds them by the index of the queue, for the
/// platform and the time, and reads no job besides those the priority always read.
/// So it is without the planner's statistics, as in production, and with them.
#[tokio::test]
async fn the_scan_reads_no_more_jobs_to_put_a_run_first() -> Result<()> {
    let database = Database::ready().await?;
    large(&database, true).await?;
    reads_no_more_jobs(&database).await?;
    let mut connection = database.pool.acquire().await?;
    sqlx::raw_sql("ANALYZE").execute(&mut *connection).await?;
    drop(connection);
    // A connection reads the statistics when it opens.
    let opened = Database {
        pool: database.open_pool().await?,
        directory: database.directory,
    };
    database.pool.close().await;
    reads_no_more_jobs(&opened).await?;
    opened.close().await
}

async fn reads_no_more_jobs(database: &Database) -> Result<()> {
    let mut jobs = Vec::new();
    for (statement, looks_ahead) in [(scan_before()?, false), (QUEUED_SCAN.to_owned(), true)] {
        let plan: Vec<String> = sqlx::query(sqlx::AssertSqlSafe(format!(
            "EXPLAIN QUERY PLAN {statement}"
        )))
        .fetch_all(&database.pool)
        .await?
        .iter()
        .map(|row| row.get("detail"))
        .collect();
        assert_eq!(
            plan.iter().any(|step| step
                == "SEARCH ahead USING INDEX workload_intents_queue_idx (status=? AND pool_id=? AND profile_id=? AND created_at<?)"),
            looks_ahead,
            "{plan:#?}"
        );
        jobs.push(
            plan.into_iter()
                .filter(|step| step.contains(" wj ") || step.contains(" wr "))
                .collect::<Vec<_>>(),
        );
    }
    assert_eq!(jobs[0], jobs[1], "the jobs read before and now");
    assert!(
        !jobs[1].is_empty() && jobs[1].iter().all(|step| step.starts_with("SEARCH ")),
        "{jobs:?}"
    );
    Ok(())
}

/// How long the scan takes, by hand, in a release build:
/// `cargo test --release -p gridops-core --lib -- --ignored --nocapture how_long_the_scan_takes`.
#[tokio::test]
#[ignore = "a measurement, not a check (#437)"]
async fn how_long_the_scan_takes() -> Result<()> {
    println!("200 requests, 140,300 jobs, 300 of them waiting; milliseconds, the best of 20");
    println!("| 20 of the requests are for runs | before | now |\n|---|---|---|");
    for runs in [false, true] {
        let database = Database::ready().await?;
        large(&database, runs).await?;
        let mut best = Vec::new();
        for statement in [scan_before()?, QUEUED_SCAN.to_owned()] {
            let mut fastest = f64::INFINITY;
            for _ in 0..20 {
                let started = std::time::Instant::now();
                let rows = sqlx::query(sqlx::AssertSqlSafe(statement.clone()))
                    .bind(now_millis())
                    .bind(100)
                    .fetch_all(&database.pool)
                    .await?;
                assert_eq!(rows.len(), 100);
                fastest = fastest.min(started.elapsed().as_secs_f64() * 1_000.0);
            }
            best.push(fastest);
        }
        println!("| {runs} | {:.2} | {:.2} |", best[0], best[1]);
        database.close().await?;
    }
    Ok(())
}

/// Which machines count for a run of repository 10: those with the grants its runner
/// needs, whatever keeps them from taking it now, but for retired ones.
#[tokio::test]
async fn a_machine_that_may_serve_a_repository_counts_also_when_it_can_not_now() -> Result<()> {
    let database = Database::ready().await?;
    configure_default(&database).await?;
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(database.directory.path().join("test.sqlite"))
                .foreign_keys(false),
        )
        .await?;
    let native =
        "UPDATE pool_execution_profiles SET runtime_kind='native_process',execution_os='macos';";
    let mut wrong = Vec::new();
    for (what, change, expected) in [
        ("ready", String::new(), true),
        (
            "away, full and under pressure",
            format!(
                "UPDATE fleet_hosts SET last_heartbeat_at={},authority_expires_at=1,pressure_state='pressured';
                 UPDATE host_resource_domains SET cpu_millis=0;",
                now_millis() - 9 * 60_000
            ),
            true,
        ),
        (
            "silent for a day",
            format!(
                "UPDATE fleet_hosts SET last_heartbeat_at={}",
                now_millis() - 24 * 60 * 60_000
            ),
            true,
        ),
        (
            "granted no Docker socket",
            "UPDATE pool_execution_profiles SET requires_docker_socket=1".to_owned(),
            false,
        ),
        (
            "granted the Docker socket",
            "UPDATE pool_execution_profiles SET requires_docker_socket=1;
             UPDATE host_target_grants SET allow_docker_socket=1"
                .to_owned(),
            true,
        ),
        (
            "granted no interactive session",
            "UPDATE pool_execution_profiles SET requires_interactive=1".to_owned(),
            false,
        ),
        (
            "granted interactive sessions",
            "UPDATE pool_execution_profiles SET requires_interactive=1;
             UPDATE host_target_grants SET allow_interactive=1"
                .to_owned(),
            true,
        ),
        (
            "paused",
            "UPDATE fleet_hosts SET lifecycle_state='paused'".to_owned(),
            true,
        ),
        (
            "retired",
            "UPDATE fleet_hosts SET lifecycle_state='retired'".to_owned(),
            false,
        ),
        (
            "with its backend off",
            "UPDATE host_backends SET enabled=0".to_owned(),
            true,
        ),
        (
            "of another architecture",
            "UPDATE pool_execution_profiles SET architecture='x64'".to_owned(),
            false,
        ),
        (
            "of another system",
            "UPDATE pool_execution_profiles SET execution_os='macos'".to_owned(),
            false,
        ),
        (
            "of another runtime",
            "UPDATE pool_execution_profiles SET runtime_kind='tart_vm'".to_owned(),
            false,
        ),
        (
            "not selected",
            format!(
                "INSERT INTO profile_host_selectors (profile_id,kind,host_id) VALUES ('{PROFILE}','host','{WINDOWS_HOST}')"
            ),
            false,
        ),
        (
            "with its grant revoked",
            "UPDATE host_target_grants SET revoked_at=1".to_owned(),
            false,
        ),
        (
            "granted only for an earlier installation of the app",
            "INSERT INTO installations (id,account_id,account_login,account_type,target_type,repository_selection,created_at,updated_at)
               SELECT 77,account_id+1000,account_login,account_type,target_type,repository_selection,1,1 FROM installations LIMIT 1;
             UPDATE repositories SET installation_id=77"
                .to_owned(),
            false,
        ),
        (
            "granted for a target that is retired",
            "UPDATE fleet_ci_targets SET retired_at=1".to_owned(),
            false,
        ),
        (
            "granted no runners",
            "UPDATE host_target_grants SET allow_schedule=0".to_owned(),
            false,
        ),
        (
            "not trusted with native jobs",
            native.to_owned(),
            false,
        ),
        (
            "trusted with native jobs",
            format!("{native} UPDATE host_target_grants SET allow_native=1"),
            true,
        ),
    ] {
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!("BEGIN; {change}")))
            .execute(&pool)
            .await?;
        let granted = repository_granted(&pool, PROFILE, 10).await?;
        let another = repository_granted(&pool, PROFILE, 11).await?;
        let now = repository_served_now(&pool, PROFILE, 10).await?;
        sqlx::raw_sql("ROLLBACK").execute(&pool).await?;
        let away = [
            "away, full and under pressure",
            "silent for a day",
            "paused",
            "with its backend off",
        ];
        if now != (expected && !away.contains(&what)) {
            wrong.push(format!("a machine {what}: takes work for it now: {now}"));
        }
        if granted != expected || another {
            wrong.push(format!(
                "a machine {what}: {granted}, not {expected}; another repository: {another}"
            ));
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    pool.close().await;
    database.close().await
}
