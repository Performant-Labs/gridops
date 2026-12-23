//! Runners registered for one workflow run (#409): which pool serves a job
//! that asks for `<pool label>--run-<run id>`, in which order, and that
//! the migration rewrites no big table.
//!
//! On real files opened by `connect_database_path`. The label table is
//! `testdata/per-run-labels.json`; the API's webhook test reads it too, so
//! every matcher is held to the same cases.

use std::collections::BTreeMap;

use anyhow::{Context as _, Result};
use gridops_core::{
    connect_database_path,
    fleet::targets::{self, FleetSettingsInput},
    now_millis,
    per_run::{
        RUN_NEEDS_RUNNER, RUNNERS_ON_THE_WAY, RUNNERS_WITH_AN_OPEN_JOB, SETTLED_RUN_RUNNERS,
        SETTLED_RUNNERS, UNWANTED_RUN_STARTS, parse_run_label, requested_labels,
    },
    queued_job_ownership,
};
use serde::Deserialize;
use serde_json::json;
use sqlx::{Row as _, SqlitePool, migrate::Migrator};

static MIGRATOR: Migrator = sqlx::migrate!("../../migrations");

/// The last migration before #409's.
const BEFORE: i64 = 67;

const MINUTE: i64 = 60_000;

/// One line of the label table: a pool, a job of `run` that asks for
/// `label`, and whether the pool serves it.
#[derive(Debug, Deserialize)]
struct LabelCase {
    name: String,
    pool: String,
    #[serde(default)]
    exclusive: bool,
    label: String,
    run: i64,
    served: bool,
}

fn label_table() -> Result<Vec<LabelCase>> {
    Ok(serde_json::from_str(include_str!(
        "../../../testdata/per-run-labels.json"
    ))?)
}

struct Db {
    pool: SqlitePool,
    /// Removed on drop, after everything that uses it.
    directory: tempfile::TempDir,
}

impl Db {
    /// One organization with repositories 10 and 11, and `extra` on top.
    async fn new(extra: &str) -> Result<Self> {
        let directory = tempfile::Builder::new()
            .prefix("gridops-per-run-")
            .tempdir()?;
        let pool = connect_database_path(&directory.path().join("db.sqlite")).await?;
        sqlx::raw_sql(
            "INSERT INTO installations (id,account_id,account_login,account_type,target_type,repository_selection,created_at,updated_at)
               VALUES (1,1,'octo-org','Organization','Organization','all',1,1);
             INSERT INTO repositories (id,installation_id,owner,name,full_name,private,default_branch,html_url,last_synced_at,created_at,updated_at)
               VALUES (10,1,'octo-org','app','octo-org/app',0,'main','https://github.com/octo-org/app',1,1,1),
                      (11,1,'octo-org','web','octo-org/web',0,'main','https://github.com/octo-org/web',1,1,1);",
        )
        .execute(&pool)
        .await?;
        let db = Self { pool, directory };
        db.sql(extra).await?;
        Ok(db)
    }

    async fn sql(&self, sql: &str) -> Result<()> {
        sqlx::raw_sql(sqlx::AssertSqlSafe(sql.to_owned()))
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Turns the pools' per-run setting on, once migration 0068 has added it.
    /// Before that a pool keeps today's behaviour, and a test fails on that.
    async fn turn_on(&self) -> Result<()> {
        if has_column(&self.pool, "runner_pools", "per_run_runners").await? {
            self.sql("UPDATE runner_pools SET per_run_runners=1")
                .await?;
        }
        Ok(())
    }

    /// The pool that owns each queued job, by job id.
    async fn owners(&self) -> Result<BTreeMap<i64, String>> {
        Ok(queued_job_ownership(&self.pool)
            .await?
            .into_iter()
            .map(|owner| (owner.job_id, owner.pool_id))
            .collect())
    }

    async fn close(self) -> Result<()> {
        self.pool.close().await;
        self.directory.close()?;
        Ok(())
    }
}

async fn has_column(pool: &SqlitePool, table: &str, name: &str) -> Result<bool> {
    Ok(
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pragma_table_info(?) WHERE name=?)")
            .bind(table)
            .bind(name)
            .fetch_one(pool)
            .await?,
    )
}

/// An organization Docker pool that autoscales up to `max` runners.
fn pool(id: &str, label: &str, created_at: i64, max: i64) -> String {
    format!(
        r#"INSERT INTO runner_pools (id,installation_id,name,scope,provider,providers,labels,image,docker_image,tart_image,max_count,autoscaling_enabled,created_at,updated_at)
             VALUES ('{id}',1,'{id}','organization','docker','["docker"]','["{label}"]','runner:latest','runner:latest','',{max},1,{created_at},{created_at});"#
    )
}

/// Run `id` of repository `repository`, with one queued job of the same id.
fn run_with_job(id: i64, repository: i64, event: &str, queued_at: i64, label: &str) -> String {
    format!(
        r#"INSERT INTO workflow_runs (id,repository_id,workflow_name,run_number,event,status,head_sha,html_url,github_created_at,github_updated_at,created_at,updated_at)
             VALUES ({id},{repository},'CI',1,'{event}','queued','abc','https://github.com/octo-org/app/actions/runs/{id}',{queued_at},{queued_at},{queued_at},{queued_at});
           INSERT INTO workflow_jobs (id,run_id,name,status,labels,html_url,created_at,updated_at)
             VALUES ({id},{id},'job-{id}','queued','["{label}"]','https://github.com/octo-org/app/actions/runs/{id}/job/{id}',{queued_at},{queued_at});"#
    )
}

/// The queue's ownership (the SQL matcher, for a pool on the built-in host and
/// one on machines) and fleet placement (a Rust matcher) serve exactly the
/// label table's jobs. The table has a wrong run id, `--run-`
/// inside a pool label, upper case, leading zeros, an empty pool label and
/// numbers no run id can be.
#[tokio::test]
async fn every_matcher_serves_exactly_the_jobs_of_the_label_table() -> Result<()> {
    let db = Db::new(&pool("pool", "unset", 1, 5)).await?;
    let mut wrong = Vec::new();
    for fleet in [false, true] {
        if fleet {
            let settings: FleetSettingsInput = serde_json::from_value(json!({
                "enabled": true, "mode": "ephemeral", "cpuMillis": 1000, "memoryMib": 1024, "diskBytes": 0,
                "platforms": [{
                    "runtimeKind": "docker", "executionOs": "linux", "architecture": "x64",
                    "image": "", "requiresDockerSocket": true,
                }],
            }))?;
            targets::save_pool_fleet(&db.pool, "pool", &settings).await?;
        }
        for case in label_table()? {
            db.sql(&format!(
                "DELETE FROM workflow_jobs; DELETE FROM workflow_runs; DELETE FROM runner_pool_exclusive_labels;
                 {} UPDATE runner_pools SET labels='[\"{}\"]'; {}",
                if case.exclusive {
                    "INSERT INTO runner_pool_exclusive_labels (pool_id) VALUES ('pool');"
                } else {
                    ""
                },
                case.pool,
                run_with_job(case.run, 10, "push", 1, &case.label),
            ))
            .await?;
            let owned = !db.owners().await?.is_empty();
            if owned != case.served {
                wrong.push(format!(
                    "{} ({} on {}): owned: {owned}",
                    case.name, case.label, case.pool
                ));
            }
            if fleet {
                let profiles = targets::pool_profiles(&db.pool, "pool").await?;
                let profile = profiles.first().context("the pool's platform")?;
                let placed = targets::platform_jobs(
                    &db.pool,
                    "pool",
                    std::slice::from_ref(&case.pool),
                    &profiles,
                    &profile.id,
                )
                .await?
                .len();
                if placed != usize::from(case.served) {
                    wrong.push(format!(
                        "{} ({} on {}): {placed} jobs for its machines",
                        case.name, case.label, case.pool
                    ));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
    db.close().await
}

/// A per-run label chooses among the pools that carry its pool label as the
/// plain label does: "Choose first" and "Choose last", a full pool passing
/// jobs on, a paused pool, and each pool's repositories.
#[tokio::test]
async fn a_per_run_job_goes_to_the_pool_its_plain_label_would() -> Result<()> {
    const LABEL: &str = "self-hosted-linux-fast";
    let pools = format!("{}{}", pool("old", LABEL, 1, 2), pool("new", LABEL, 2, 9));
    let scenarios = [
        ("room in the oldest pool first", String::new()),
        (
            "choose first",
            "UPDATE runner_pools SET choose_first=1 WHERE id='new';".to_owned(),
        ),
        (
            "choose last",
            "UPDATE runner_pools SET choose_last=1 WHERE id='old';".to_owned(),
        ),
        (
            "a paused pool",
            "UPDATE runner_pools SET paused=1 WHERE id='old';".to_owned(),
        ),
        (
            "a pool of another repository",
            "UPDATE runner_pools SET scope='repository',repository_id=11 WHERE id='old';
             INSERT INTO runner_pool_repositories (pool_id,repository_id,created_at) VALUES ('old',11,1);"
                .to_owned(),
        ),
    ];
    for (what, setup) in scenarios {
        let mut owners = Vec::new();
        for per_run in [false, true] {
            let db = Db::new(&format!("{pools}{setup}")).await?;
            for id in 100..104 {
                let label = if per_run {
                    format!("{LABEL}--run-{id}")
                } else {
                    LABEL.to_owned()
                };
                db.sql(&run_with_job(id, 10, "push", id, &label)).await?;
            }
            owners.push(db.owners().await?);
            db.close().await?;
        }
        assert_eq!(owners[0].len(), 4, "{what}: the setup");
        assert_eq!(owners[1], owners[0], "{what}: per-run against plain");
    }
    Ok(())
}

/// With the setting on, ownership hands out room in the order runs are
/// served: the merge-queue run gets the first pool's last place though an
/// ordinary run is older. If ownership kept another order than the choice of
/// the next runner's run, the two would disagree about this place.
#[tokio::test]
async fn ownership_gives_the_first_pools_last_place_to_the_run_served_first() -> Result<()> {
    const LABEL: &str = "self-hosted-linux-fast";
    let now = now_millis();
    let db = Db::new(&format!(
        "{}{}{}{}",
        pool("first", LABEL, 1, 1),
        pool("second", LABEL, 2, 9),
        run_with_job(
            200,
            10,
            "pull_request",
            now - 5 * MINUTE,
            &format!("{LABEL}--run-200")
        ),
        run_with_job(
            201,
            10,
            "merge_group",
            now - MINUTE,
            &format!("{LABEL}--run-201")
        ),
    ))
    .await?;
    db.turn_on().await?;
    assert_eq!(
        db.owners().await?,
        BTreeMap::from([(200, "second".to_owned()), (201, "first".to_owned())])
    );
    db.close().await
}

/// The brief's rule that SQL and the Rust parser agree on what the label of a
/// job's own run is, over every label of the table and a job's other labels.
#[tokio::test]
async fn the_sql_and_the_rust_parser_name_the_same_labels_as_a_runs_own() -> Result<()> {
    const OWN_IN_SQL: &str = concat!(
        "SELECT ",
        gridops_core::own_run_label!("job", "?1"),
        " FROM (SELECT ?2 AS run_id,?3 AS labels) job"
    );
    let db = Db::new("").await?;
    let mut cases = label_table()?
        .into_iter()
        .map(|case| {
            let own = parse_run_label(&case.label).is_some_and(|label| label.run_id == case.run);
            (vec![case.label], case.run, own)
        })
        .collect::<Vec<_>>();
    let label = "a--run-1--run-2";
    for (others, own) in [
        (vec!["self-hosted", "Linux", "X64"], true),
        (vec!["A--RUN-1--RUN-2"], true),
        (vec!["shared"], false),
        (vec!["a--run-1--run-3"], false),
    ] {
        let labels = [vec![label], others].concat();
        cases.push((labels.into_iter().map(str::to_owned).collect(), 2, own));
    }
    for (labels, run, own) in cases {
        let rust = requested_labels(&labels, run);
        let sql: bool = sqlx::query_scalar(OWN_IN_SQL)
            .bind(&labels[0])
            .bind(run)
            .bind(serde_json::to_string(&labels)?)
            .fetch_one(&db.pool)
            .await?;
        assert_eq!(
            (rust.run_label.is_some(), sql),
            (own, own),
            "{labels:?} of run {run}: (Rust, SQL)"
        );
        if !own {
            assert_eq!(rust.pool_labels, labels, "an ordinary label is kept");
        }
    }
    assert_eq!(
        requested_labels(&[label.to_owned()], 2).pool_labels,
        ["a--run-1"],
        "split at the last --run-"
    );
    db.close().await
}

/// #405: the one test for "idle for certain" also holds for a plain runner. It
/// was registered for no run, so an open job of any run that names it, by name,
/// by GitHub id or as its current job, keeps it although it is not marked busy.
/// A finished job does not.
#[tokio::test]
async fn an_open_job_of_any_run_that_names_a_plain_runner_keeps_it() -> Result<()> {
    let label = "self-hosted-linux-fast";
    let db = Db::new(&format!(
        "{}{} INSERT INTO runners (id,pool_id,name,github_runner_id,status,busy,registered_at,created_at,updated_at)
           VALUES ('r-1','pool','runner-1',501,'online',0,1,1,1);",
        pool("pool", label, 1, 5),
        run_with_job(100, 11, "push", 1, label),
    ))
    .await?;
    let settled = async || -> Result<Vec<String>> {
        Ok(sqlx::query_scalar(SETTLED_RUNNERS)
            .bind(r#"["r-1"]"#)
            .bind(now_millis())
            .fetch_all(&db.pool)
            .await?)
    };
    assert_eq!(settled().await?, ["r-1"], "no job names it");
    let mut idle = Vec::new();
    for (named_by, link) in [
        (
            "name",
            "UPDATE workflow_jobs SET runner_name='runner-1' WHERE id=100",
        ),
        (
            "GitHub id",
            "UPDATE workflow_jobs SET runner_id=501 WHERE id=100",
        ),
        (
            "current job",
            "UPDATE runners SET current_job_id=100 WHERE id='r-1'",
        ),
    ] {
        db.sql(&format!(
            "UPDATE workflow_jobs SET status='in_progress',runner_name=NULL,runner_id=NULL WHERE id=100; {link};"
        ))
        .await?;
        if !settled().await?.is_empty() {
            idle.push(named_by);
        }
        db.sql("UPDATE workflow_jobs SET status='completed' WHERE id=100")
            .await?;
        assert_eq!(settled().await?, ["r-1"], "finished, named by {named_by}");
    }
    assert!(
        idle.is_empty(),
        "idle though an open job names it by: {idle:?}"
    );
    db.close().await
}

/// A pool whose provisioning circuit is open starts nothing, and no idle runner
/// of another pool can take a per-run job: that job moves to a pool with room,
/// while a plain job stays. With no other pool it stays where it was.
#[tokio::test]
async fn a_per_run_job_passes_over_a_pool_whose_circuit_is_open() -> Result<()> {
    const LABEL: &str = "self-hosted-linux-fast";
    let db = Db::new(&format!(
        "{}{}{}{} UPDATE runner_pools SET provision_circuit_open=1 WHERE id='old';",
        pool("old", LABEL, 1, 9),
        pool("new", LABEL, 2, 9),
        run_with_job(100, 10, "push", 100, &format!("{LABEL}--run-100")),
        run_with_job(101, 10, "push", 101, LABEL),
    ))
    .await?;
    assert_eq!(
        db.owners().await?,
        BTreeMap::from([(100, "new".to_owned()), (101, "old".to_owned())])
    );
    db.sql("UPDATE runner_pools SET paused=1 WHERE id='new'")
        .await?;
    assert_eq!(
        db.owners().await?,
        BTreeMap::from([(100, "old".to_owned()), (101, "old".to_owned())])
    );
    db.close().await
}

/// The clean-up's reads and the count of a run's runners search `runners` and
/// `workflow_jobs` through an index: production's database is large.
#[tokio::test]
async fn the_count_and_the_clean_up_scan_neither_runners_nor_workflow_jobs() -> Result<()> {
    let db = Db::new("").await?;
    let mut wrong = Vec::new();
    for (name, statement, tables) in [
        (
            "RUN_NEEDS_RUNNER",
            RUN_NEEDS_RUNNER,
            &["waiting_job", "coming"][..],
        ),
        ("RUNNERS_ON_THE_WAY", RUNNERS_ON_THE_WAY, &["runners"]),
        (
            "SETTLED_RUN_RUNNERS",
            SETTLED_RUN_RUNNERS,
            &["runner", "taken", "asking"],
        ),
        (
            "UNWANTED_RUN_STARTS",
            UNWANTED_RUN_STARTS,
            &["runner", "asking"],
        ),
        ("SETTLED_RUNNERS", SETTLED_RUNNERS, &["runner", "taken"]),
        (
            "RUNNERS_WITH_AN_OPEN_JOB",
            RUNNERS_WITH_AN_OPEN_JOB,
            &["runner", "taken"],
        ),
    ] {
        let plan: Vec<String> = sqlx::query(sqlx::AssertSqlSafe(format!(
            "EXPLAIN QUERY PLAN {statement}"
        )))
        .fetch_all(&db.pool)
        .await?
        .iter()
        .map(|row| row.get("detail"))
        .collect();
        for table in tables {
            // Walking the partial index of the open jobs reads no finished one.
            // A per-run runner takes its own run's jobs only, so its job
            // check searches that run's and walks nothing.
            let bounded = |step: &String| {
                step.starts_with(&format!("SEARCH {table} "))
                    || (step.contains("workflow_jobs_open_created_idx")
                        && (name, *table) != ("SETTLED_RUN_RUNNERS", "taken"))
            };
            let steps = plan
                .iter()
                .filter(|step| {
                    let step = format!("{step} ");
                    step.starts_with(&format!("SEARCH {table} "))
                        || step.starts_with(&format!("SCAN {table} "))
                })
                .collect::<Vec<_>>();
            if steps.is_empty() || !steps.into_iter().all(bounded) {
                wrong.push(format!("{name}, {table}: {plan:#?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    db.close().await
}

/// The page at which SQLite keeps a table's rows: another number means the
/// table was built again, which on production rewrites millions of rows.
async fn root_page(pool: &SqlitePool, table: &str) -> Result<i64> {
    Ok(
        sqlx::query_scalar("SELECT rootpage FROM sqlite_master WHERE type='table' AND name=?")
            .bind(table)
            .fetch_one(pool)
            .await?,
    )
}

/// The migration adds columns and indexes only: it builds neither `runners`
/// nor `workflow_jobs` again. (What the columns hold for existing rows is in
/// `fleet_schema`'s upgrade tests.)
#[tokio::test]
async fn the_migration_rewrites_no_big_table() -> Result<()> {
    let directory = tempfile::Builder::new()
        .prefix("gridops-per-run-migration-")
        .tempdir()?;
    let database = sqlx::sqlite::SqlitePoolOptions::new()
        .connect_with(
            sqlx::sqlite::SqliteConnectOptions::new()
                .filename(directory.path().join("db.sqlite"))
                .create_if_missing(true)
                .foreign_keys(true),
        )
        .await?;
    MIGRATOR.run_to(BEFORE, &database).await?;
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "INSERT INTO installations (id,account_id,account_login,account_type,target_type,repository_selection,created_at,updated_at)
           VALUES (1,1,'octo-org','Organization','Organization','all',1,1);
         {} INSERT INTO runners (id,pool_id,name,status,created_at,updated_at) VALUES ('runner-1','pool','runner-1','online',1,1);",
        pool("pool", "self-hosted-linux-fast", 1, 5)
    )))
    .execute(&database)
    .await?;
    let before = (
        root_page(&database, "runners").await?,
        root_page(&database, "workflow_jobs").await?,
    );
    let next = MIGRATOR
        .iter()
        .map(|migration| migration.version)
        .filter(|version| *version > BEFORE)
        .min();
    assert!(next.is_some(), "no migration follows {BEFORE:04}");
    MIGRATOR.run_to(next.unwrap_or(BEFORE), &database).await?;

    assert!(
        has_column(&database, "runners", "target_run_id").await?,
        "the migration after {BEFORE:04} is not #409's"
    );
    assert_eq!(
        (
            root_page(&database, "runners").await?,
            root_page(&database, "workflow_jobs").await?,
        ),
        before,
        "a big table was built again"
    );
    database.close().await;
    directory.close()?;
    Ok(())
}
