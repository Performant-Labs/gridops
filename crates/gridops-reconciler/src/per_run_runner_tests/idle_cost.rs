//! What it costs to find the idle runners that waiting jobs need (#409). The
//! claims read it under the write lock, and every webhook waits for that: with
//! thousands of open jobs beside a hundred idle runners it must not look at each
//! job once per runner.
//!
//! Counted in instructions of `SQLite`'s virtual machine, which are the same on a
//! busy machine as on an idle one. The times are measured by hand
//! ([`how_long_the_reads_take`]).

use std::sync::atomic::AtomicU64;

use gridops_core::idle_runner::runners_jobs_need;

use super::blocked_starts::warm_fleet;
use super::silent_machines::another_run;
use super::*;

/// Labels a runner of `pool-gh` takes jobs by, and labels it doesn't.
const TAKEABLE: [&str; 3] = [
    r#"["self-hosted-linux-fast"]"#,
    r#"["self-hosted","linux","shared"]"#,
    r#"["self-hosted","linux","x64"]"#,
];
const OTHERS: [&str; 3] = [
    r#"["ubuntu-latest"]"#,
    r#"["self-hosted","linux","gpu"]"#,
    r#"["macos-latest"]"#,
];

/// `pool-gh` with `count` runners on its machine, idle for five minutes, and run
/// 100, whose start request waits for that machine.
async fn idle_runners(count: usize) -> Result<Fleet> {
    let (fleet, first) = warm_fleet(1, 500, 1).await?;
    let database = &fleet.setup.app.database;
    switch(database, true).await?;
    later(database, 5).await?;
    another_run(database, 100, 1).await?;
    // One connection for the temporary tables. The copies have no operations.
    let mut connection = database.acquire().await?;
    let mut run = async |statement: String| -> Result<()> {
        sqlx::raw_sql(sqlx::AssertSqlSafe(statement))
            .execute(&mut *connection)
            .await?;
        Ok(())
    };
    run("PRAGMA foreign_keys=OFF".into()).await?;
    let original = &first[0];
    for (table, by) in [
        ("runners", "id"),
        ("workload_intents", "workload_id"),
        ("workload_placements", "workload_id"),
    ] {
        run(format!(
            "CREATE TEMP TABLE one_{table} AS SELECT * FROM {table} WHERE {by}='{original}'"
        ))
        .await?;
    }
    for index in 1..=count {
        let id = |kind: u32| format!("c{kind}000000-0000-4000-8000-{index:012}");
        let (runner, intent, placement) = (id(1), id(2), id(3));
        run(format!(
            "UPDATE one_runners SET id='{runner}',name='copy-{index}',github_runner_id={};
             UPDATE one_workload_intents SET id='{intent}',workload_id='{runner}';
             UPDATE one_workload_placements SET id='{placement}',intent_id='{intent}',workload_id='{runner}',runner_id='{runner}';",
            50_000 + index
        ))
        .await?;
        if index == count {
            // The last one is the run's request, which no machine has taken.
            run("UPDATE one_runners SET status='starting',registered_at=NULL,target_run_id=100,target_run_label='self-hosted-linux-fast--run-100';
                 UPDATE one_workload_intents SET status='queued';
                 INSERT INTO runners SELECT * FROM one_runners;
                 INSERT INTO workload_intents SELECT * FROM one_workload_intents;"
                .into())
            .await?;
        } else {
            run("INSERT INTO runners SELECT * FROM one_runners;
                 INSERT INTO workload_intents SELECT * FROM one_workload_intents;
                 INSERT INTO workload_placements SELECT * FROM one_workload_placements;"
                .into())
            .await?;
        }
    }
    run("DROP TABLE one_runners; DROP TABLE one_workload_intents; DROP TABLE one_workload_placements; PRAGMA foreign_keys=ON".into())
        .await?;
    drop(connection);
    assert_eq!(
        idle_ids(database).await?.len(),
        count,
        "the setup: idle runners"
    );
    Ok(fleet)
}

async fn idle_ids(database: &SqlitePool) -> Result<Vec<String>> {
    Ok(sqlx::query_scalar(
        "SELECT id FROM runners WHERE pool_id='pool-gh' AND status='online' ORDER BY id",
    )
    .fetch_all(database)
    .await?)
}

/// `count` more plain jobs, queued for an hour in repositories 10 and 11, five
/// to a run, the first `takeable` of which the runners could take.
async fn open_jobs(
    database: &SqlitePool,
    from: usize,
    count: usize,
    takeable: usize,
) -> Result<()> {
    let queued = now_millis() - 60 * MINUTE;
    let labels = |sets: [&str; 3]| {
        format!(
            "CASE i%3 WHEN 0 THEN '{}' WHEN 1 THEN '{}' ELSE '{}' END",
            sets[0], sets[1], sets[2]
        )
    };
    sql(
        database,
        &format!(
            "WITH RECURSIVE n(i) AS (SELECT {from} UNION ALL SELECT i+1 FROM n WHERE i+1<{from}+{count})
             INSERT INTO workflow_runs (id,repository_id,workflow_name,run_number,event,status,head_sha,html_url,github_created_at,github_updated_at,created_at,updated_at)
               SELECT 1000000+i,10+i/5%2,'CI',1,'push','in_progress','abc','https://github.com/octo-org/app/actions/runs/'||i,1,1,1,1 FROM n WHERE i%5=0;
             WITH RECURSIVE n(i) AS (SELECT {from} UNION ALL SELECT i+1 FROM n WHERE i+1<{from}+{count})
             INSERT INTO workflow_jobs (id,run_id,name,status,labels,html_url,created_at,updated_at)
               SELECT 2000000+i,1000000+i/5*5,'job-'||i,'queued',CASE WHEN i<{from}+{takeable} THEN {} ELSE {} END,
                 'https://github.com/octo-org/app/actions/runs/1/job/'||i,{queued},{queued} FROM n",
            labels(TAKEABLE),
            labels(OTHERS)
        ),
    )
    .await
}

/// How many instructions `SQLite` runs to find the runners jobs need.
async fn instructions(database: &SqlitePool) -> Result<u64> {
    let mut connection = database.acquire().await?;
    let steps = Arc::new(AtomicU64::new(0));
    {
        let counter = Arc::clone(&steps);
        connection
            .lock_handle()
            .await?
            .set_progress_handler(1, move || {
                counter.fetch_add(1, Ordering::Relaxed);
                true
            });
    }
    let needed = runners_jobs_need(&mut *connection, "pool-gh", past_grace(), &[]).await;
    connection.lock_handle().await?.remove_progress_handler();
    assert!(!needed?.is_empty(), "the setup: jobs need runners");
    Ok(steps.load(Ordering::Relaxed))
}

fn past_grace() -> i64 {
    now_millis() - 2 * MINUTE
}

/// A runner more costs less than a look at each open job, and a job more costs
/// the same whether ten runners could take it or sixty.
#[tokio::test]
async fn the_open_jobs_are_not_read_again_for_every_runner() -> Result<()> {
    const JOBS: usize = 300;
    let mut costs = Vec::new();
    for runners in [10, 60] {
        let fleet = idle_runners(runners).await?;
        let database = &fleet.setup.app.database;
        open_jobs(database, 0, JOBS, JOBS).await?;
        let some = instructions(database).await?;
        open_jobs(database, JOBS, JOBS, JOBS).await?;
        costs.push((some, instructions(database).await?));
        fleet.finish().await?;
    }
    let [(few_some, few_many), (more_some, more_many)] = costs[..] else {
        unreachable!("two sizes");
    };
    let jobs = JOBS as u64;
    let per_runner = more_many.saturating_sub(few_many) / 50;
    let per_job = (
        few_many.saturating_sub(few_some) / jobs,
        more_many.saturating_sub(more_some) / jobs,
    );
    assert!(
        per_runner < 2 * jobs && per_job.1 <= per_job.0 + per_job.0 / 10 + 1,
        "instructions: {per_runner} for a runner more beside {} jobs, and for a job more {} with 10 runners, {} with 60",
        2 * JOBS,
        per_job.0,
        per_job.1
    );
    Ok(())
}

/// How long the reads take, by hand, in a release build:
/// `cargo test --release -p gridops-reconciler -- --ignored --nocapture how_long_the_reads_take`.
#[tokio::test]
#[ignore = "a measurement, not a check (#409)"]
async fn how_long_the_reads_take() -> Result<()> {
    let version: String = sqlx::query_scalar("SELECT sqlite_version()")
        .fetch_one(&SqlitePool::connect("sqlite::memory:").await?)
        .await?;
    println!("SQLite {version}; milliseconds, the best of three (of one from a second on)");
    println!("| runners | open jobs | takeable | what | ms |\n|---|---|---|---|---|");
    for (runners, jobs, takeable) in [
        (20, 1_000, 1_000),
        (100, 1_000, 1_000),
        (100, 3_000, 0),
        (100, 3_000, 300),
        (100, 3_000, 3_000),
    ] {
        let fleet = idle_runners(runners).await?;
        let database = &fleet.setup.app.database;
        open_jobs(database, 0, jobs, takeable).await?;
        let first = idle_ids(database).await?.swap_remove(0);
        for what in ["needed", "pick", "claim"] {
            let mut best = f64::INFINITY;
            for _ in 0..3 {
                let millis = timed(database, what, &first).await?;
                best = best.min(millis);
                if millis > 1_000.0 {
                    break;
                }
            }
            println!("| {runners} | {jobs} | {takeable} | {what} | {best:.1} |");
        }
        fleet.finish().await?;
    }
    Ok(())
}

/// The milliseconds of one read, or of one claim in a transaction that is rolled
/// back.
async fn timed(database: &SqlitePool, what: &str, runner: &str) -> Result<f64> {
    let (arch, cutoff, now) = label_binds();
    let mut transaction = database.begin_with("BEGIN IMMEDIATE").await?;
    let started = std::time::Instant::now();
    match what {
        "needed" => {
            runners_jobs_need(&mut *transaction, "pool-gh", past_grace(), &[]).await?;
        }
        "pick" => {
            sqlx::query(IDLE_FLEET_RUNNERS)
                .bind("pool-gh")
                .bind(past_grace())
                .bind(past_grace())
                .bind(cutoff)
                .bind(now)
                .bind(arch)
                .bind(cutoff)
                .bind(now)
                .bind(cutoff)
                .bind(now)
                .bind("[]")
                .fetch_all(&mut *transaction)
                .await?;
        }
        "claim" => {
            sqlx::query(CLAIM_IDLE_FLEET_RUNNER)
                .bind(now_millis())
                .bind(runner)
                .bind(past_grace())
                .bind(past_grace())
                .bind(cutoff)
                .bind(now)
                .bind(arch)
                .bind(cutoff)
                .bind(now)
                .bind(cutoff)
                .bind(now)
                .bind("[]")
                .execute(&mut *transaction)
                .await?;
        }
        what => bail!("no measurement {what}"),
    }
    let millis = started.elapsed().as_secs_f64() * 1_000.0;
    transaction.rollback().await?;
    Ok(millis)
}
