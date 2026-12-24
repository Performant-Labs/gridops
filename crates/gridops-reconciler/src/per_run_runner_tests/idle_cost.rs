//! What it costs to find the idle runners that waiting jobs need (#409). The
//! claims read it under the write lock, and every webhook waits for that: with
//! thousands of open jobs beside a hundred idle runners it must not look at each
//! job once per runner.
//!
//! Counted in instructions of `SQLite`'s virtual machine, which are the same on a
//! busy machine as on an idle one. The times are measured by hand
//! ([`how_long_the_reads_take`]).

use std::sync::atomic::AtomicU64;

use gridops_core::idle_runner::{LastShown, runners_jobs_need};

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
    run(format!(
        "UPDATE runner_pools SET max_count={count} WHERE id='pool-gh'"
    ))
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

/// What is counted and timed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Read {
    /// [`runners_jobs_need`], outside the lock.
    Needed,
    /// [`IDLE_FLEET_RUNNERS`], outside the lock.
    Pick,
    /// All that a claim does under the write lock, for a run without a place in
    /// a full pool, and for work that waits for a full machine.
    ClaimForAPlace,
    ClaimForWaitingWork,
    /// [`jobs_need_runner`], the part of a claim that reads the jobs.
    ClaimedRunnersJobs,
}

impl Read {
    async fn run(self, connection: &mut SqliteConnection, runner: &str) -> Result<String> {
        let every: Vec<String> =
            sqlx::query_scalar("SELECT id FROM runners WHERE pool_id='pool-gh'")
                .fetch_all(&mut *connection)
                .await?;
        let shown = LastShown {
            listening: every.into_iter().collect(),
            ..LastShown::default()
        };
        let grace = now_millis() - 2 * MINUTE;
        Ok(match self {
            Self::Needed => runners_jobs_need(connection, "pool-gh", grace, &shown)
                .await?
                .iter()
                .count()
                .to_string(),
            Self::Pick => {
                let picked = idle_fleet_runners(connection, "pool-gh", now_millis(), &shown, false);
                picked.await?.0.len().to_string()
            }
            Self::ClaimForAPlace => {
                let run = RunnerPurpose::Run(RunTarget {
                    run_id: 100,
                    label: String::new(),
                    repository_id: 10,
                    labels: Vec::new(),
                });
                let claim = per_run::claim_for_a_place(
                    connection,
                    "pool-gh",
                    runner,
                    Some((&run, 0)),
                    &shown,
                );
                format!("{:?}", claim.await?)
            }
            Self::ClaimedRunnersJobs => {
                let needed = jobs_need_runner(connection, "pool-gh", runner, grace, &shown);
                needed.await?.to_string()
            }
            Self::ClaimForWaitingWork => {
                let claim = claim_for_waiting_work(connection, "pool-gh", runner, &shown, false);
                format!("{:?}", claim.await?)
            }
        })
    }
}

/// How many instructions `SQLite` runs for `read`, which is rolled back.
async fn instructions(database: &SqlitePool, read: Read) -> Result<(u64, String)> {
    let runner = idle_ids(database).await?.swap_remove(0);
    let mut transaction = database.begin_with("BEGIN IMMEDIATE").await?;
    let steps = Arc::new(AtomicU64::new(0));
    let counter = Arc::clone(&steps);
    transaction
        .lock_handle()
        .await?
        .set_progress_handler(1, move || {
            counter.fetch_add(1, Ordering::Relaxed);
            true
        });
    let answer = read.run(&mut transaction, &runner).await;
    transaction.lock_handle().await?.remove_progress_handler();
    transaction.rollback().await?;
    Ok((steps.load(Ordering::Relaxed), answer?))
}

/// A runner more costs less than a look at each open job, and a job more costs
/// the same with ten runners as with sixty: for the reads outside the lock, and
/// for all that either claim does under it. With jobs that every runner could
/// take, so that a claim ends because the runner is needed, and with jobs that
/// none could take, so that it succeeds.
#[tokio::test]
async fn the_open_jobs_are_not_read_again_for_every_runner() -> Result<()> {
    const JOBS: usize = 300;
    const READS: [Read; 4] = [
        Read::Needed,
        Read::Pick,
        Read::ClaimForAPlace,
        Read::ClaimForWaitingWork,
    ];
    let mut wrong = Vec::new();
    for takeable in [JOBS, 0] {
        let mut costs = Vec::new();
        for runners in [10, 60] {
            let fleet = idle_runners(runners).await?;
            let database = &fleet.setup.app.database;
            open_jobs(database, 0, JOBS, takeable).await?;
            let mut some = Vec::new();
            for read in READS {
                some.push(instructions(database, read).await?.0);
            }
            open_jobs(database, JOBS, JOBS, takeable).await?;
            for (read, some) in READS.into_iter().zip(some) {
                let (many, answer) = instructions(database, read).await?;
                let expected = match read {
                    Read::Needed => runners.min(takeable).to_string(),
                    Read::Pick => (if takeable == 0 { runners } else { 0 }).to_string(),
                    _ if takeable == 0 => "Taken".to_owned(),
                    _ => "Needed".to_owned(),
                };
                assert_eq!(answer, expected, "the setup, {read:?}, {takeable} takeable");
                costs.push((some, many));
            }
            fleet.finish().await?;
        }
        let jobs = JOBS as u64;
        let (few, more) = costs.split_at(READS.len());
        for ((read, few), more) in READS.iter().zip(few).zip(more) {
            let per_runner = more.1.saturating_sub(few.1) / 50;
            let per_job = [few, more].map(|(some, many)| many.saturating_sub(*some) / jobs);
            // The pick also looks at the requests each runner's machine could
            // take, whatever the number of jobs.
            let for_its_machine = if *read == Read::Pick { 8_000 } else { 0 };
            if per_runner >= 2 * jobs + for_its_machine
                || per_job[1] > per_job[0] + per_job[0] / 10 + 1
            {
                wrong.push(format!(
                    "{read:?}, {takeable} of {JOBS} takeable: {per_runner} instructions for a runner more beside {} jobs, and for a job more {} with 10 runners, {} with 60",
                    2 * JOBS,
                    per_job[0],
                    per_job[1]
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    Ok(())
}

/// A claim of a runner that no waiting job fits doesn't look at what the pool's
/// other runners could take. The whole claim only walks over their placements, to
/// see whether a place is on its way back.
#[tokio::test]
async fn a_claim_looks_at_the_other_runners_only_for_a_runner_with_jobs() -> Result<()> {
    let mut costs = Vec::new();
    for runners in [10, 60] {
        let fleet = idle_runners(runners).await?;
        let database = &fleet.setup.app.database;
        open_jobs(database, 0, 100, 0).await?;
        let (jobs, needed) = instructions(database, Read::ClaimedRunnersJobs).await?;
        let (claim, answer) = instructions(database, Read::ClaimForWaitingWork).await?;
        assert_eq!(
            (needed.as_str(), answer.as_str()),
            ("false", "Taken"),
            "the setup"
        );
        costs.push((jobs, claim));
        fleet.finish().await?;
    }
    assert!(
        costs[1].0 < costs[0].0 + 50 * 30 && costs[1].1 < costs[0].1 + 50 * 150,
        "instructions (for the jobs, for the claim) with 10 and with 60 runners: {costs:?}"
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
    println!("SQLite {version}; milliseconds, the best of three");
    println!("| runners | open jobs | takeable | what | ms | answer |\n|---|---|---|---|---|---|");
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
        for read in [
            Read::Needed,
            Read::Pick,
            Read::ClaimForAPlace,
            Read::ClaimForWaitingWork,
        ] {
            let mut best = (f64::INFINITY, String::new());
            for _ in 0..3 {
                let mut transaction = database.begin_with("BEGIN IMMEDIATE").await?;
                let started = std::time::Instant::now();
                let answer = read.run(&mut transaction, &first).await?;
                let millis = started.elapsed().as_secs_f64() * 1_000.0;
                transaction.rollback().await?;
                if millis < best.0 {
                    best = (millis, answer);
                }
            }
            println!(
                "| {runners} | {jobs} | {takeable} | {read:?} | {:.1} | {} |",
                best.0, best.1
            );
        }
        fleet.finish().await?;
    }
    Ok(())
}
