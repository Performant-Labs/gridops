use std::{
    fs,
    path::Path,
    str::FromStr,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result};
use sqlx::{
    ConnectOptions as _, Row as _, SqlitePool,
    migrate::Migrator,
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous},
};

use crate::Config;

static MIGRATOR: Migrator = sqlx::migrate!("../../migrations");

/// A statement that runs longer than this is logged at WARN (#179).
const SLOW_STATEMENT: Duration = Duration::from_millis(100);

/// Whether `error` is `SQLite`'s `SQLITE_BUSY`, in any of its extended forms
/// (`SQLITE_BUSY_SNAPSHOT`, `SQLITE_BUSY_TIMEOUT`, ...): the database was
/// locked, so the same work may succeed when tried again.
#[must_use]
pub fn sqlite_busy(error: &sqlx::Error) -> bool {
    error
        .as_database_error()
        .and_then(|error| error.code())
        .and_then(|code| code.parse::<i32>().ok())
        .is_some_and(|code| code & 0xff == 5)
}

pub async fn connect_database(config: &Config) -> Result<SqlitePool> {
    connect_database_path(config.database_path()).await
}

pub async fn connect_database_path(path: &Path) -> Result<SqlitePool> {
    #[cfg(any(test, feature = "test-support"))]
    prepared::lay_down(path).await?;
    open(path).await
}

async fn open(path: &Path) -> Result<SqlitePool> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).context("failed to create database directory")?;
    }
    let options = SqliteConnectOptions::from_str(&format!("sqlite://{}", path.display()))?
        .create_if_missing(true)
        .foreign_keys(true)
        .journal_mode(SqliteJournalMode::Wal)
        .synchronous(SqliteSynchronous::Normal)
        .busy_timeout(Duration::from_secs(5))
        // sqlx warns about a statement only after 1 s by default. A writer
        // that holds the lock for a few hundred milliseconds already makes
        // every other writer wait, so name anything over 100 ms. The event is
        // on the `sqlx::query` target, which each process's log filter admits.
        .log_slow_statements(log::LevelFilter::Warn, SLOW_STATEMENT);
    let pool_options = SqlitePoolOptions::new().max_connections(8);
    // Test builds time every statement and write transaction for
    // `fleet_health::speed_check` (#197).
    #[cfg(any(test, feature = "test-support"))]
    let pool_options =
        crate::fleet_health::speed_check::instrument(pool_options, options.get_filename());
    let pool = pool_options.connect_with(options).await?;
    adopt_legacy_drizzle_schema(&pool).await?;
    MIGRATOR
        .run(&pool)
        .await
        .context("failed to migrate GridOps database")?;
    Ok(pool)
}

/// Test builds only: a new database starts as a copy of one that this process
/// migrated before. Applying every migration takes 0.4 s of processor time in
/// a test build, and nearly every test opens a new database. [`open`] still
/// checks the copy's migrations, and applies any that is missing.
#[cfg(any(test, feature = "test-support"))]
mod prepared {
    use std::path::Path;

    use anyhow::{Context as _, Result};
    use tokio::sync::Mutex;

    /// The database's bytes, once there is one. Held while a file is made, so
    /// that nobody opens one that is half written.
    static DATABASE: Mutex<Option<Vec<u8>>> = Mutex::const_new(None);

    /// Puts the copy at `path`, unless a file is there. The first call makes
    /// the database the ordinary way, at its own `path`, and keeps its bytes.
    pub(super) async fn lay_down(path: &Path) -> Result<()> {
        let mut database = DATABASE.lock().await;
        if path.exists() {
            return Ok(());
        }
        if let Some(bytes) = database.as_ref() {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).context("failed to create database directory")?;
            }
            std::fs::write(path, bytes).context("failed to copy the prepared database")?;
        } else {
            // Closing the last connection moves the write-ahead log into the file.
            super::open(path).await?.close().await;
            *database = Some(std::fs::read(path).context("failed to read the prepared database")?);
        }
        Ok(())
    }
}

async fn adopt_legacy_drizzle_schema(pool: &SqlitePool) -> Result<()> {
    let has_drizzle_history = table_exists(pool, "__drizzle_migrations").await?;
    if !has_drizzle_history {
        return Ok(());
    }

    let applied_sqlx_migrations = if table_exists(pool, "_sqlx_migrations").await? {
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM _sqlx_migrations")
            .fetch_one(pool)
            .await?
    } else {
        0
    };
    if applied_sqlx_migrations > 0 {
        return Ok(());
    }

    for table in ["users", "runner_pools", "runners", "workflow_runs"] {
        anyhow::ensure!(
            table_exists(pool, table).await?,
            "legacy GridOps database is incomplete: missing {table} table"
        );
    }

    tracing::info!("adopting legacy Drizzle migration history into SQLx");
    MIGRATOR
        .skip(pool, Some(1))
        .await
        .context("failed to adopt the legacy base schema")?;

    if column_exists(pool, "runner_pools", "runner_group_id").await? {
        MIGRATOR
            .skip(pool, Some(2))
            .await
            .context("failed to adopt the legacy runner-group migration")?;
    } else {
        MIGRATOR
            .run_to(2, pool)
            .await
            .context("failed to apply the runner-group migration")?;
    }

    let autoscaling_columns = [
        "autoscaling_enabled",
        "queue_scale_factor",
        "idle_timeout_minutes",
    ];
    let mut present = 0;
    for column in autoscaling_columns {
        if column_exists(pool, "runner_pools", column).await? {
            present += 1;
        }
    }

    match present {
        0 => MIGRATOR
            .run_to(3, pool)
            .await
            .context("failed to apply the autoscaling migration")?,
        3 => MIGRATOR
            .skip(pool, Some(3))
            .await
            .context("failed to adopt the legacy autoscaling migration")?,
        _ => anyhow::bail!("legacy GridOps database has a partially applied autoscaling migration"),
    }

    Ok(())
}

async fn table_exists(pool: &SqlitePool, table: &str) -> Result<bool> {
    Ok(sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?",
    )
    .bind(table)
    .fetch_one(pool)
    .await?
        > 0)
}

async fn column_exists(pool: &SqlitePool, table: &str, column: &str) -> Result<bool> {
    Ok(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM pragma_table_info(?) WHERE name = ?")
            .bind(table)
            .bind(column)
            .fetch_one(pool)
            .await?
            > 0,
    )
}

/// Clears this deployment's default images (`GRIDOPS_RUNNER_IMAGE` and
/// `GRIDOPS_TART_RUNNER_IMAGE`) from the providers runner pools do not use,
/// and returns how many pools it changed (issue #103).
///
/// Migration 0044 clears the built-in defaults, but earlier web forms stored
/// whatever the deployment had configured, which a migration cannot know. Like
/// 0044 this clears only an exact match of a default, only for a provider the
/// pool does not use (neither `provider` nor in `providers`), and leaves
/// `updated_at` and the configuration version alone: no runner used the value.
/// A cleared image is `''` and the API stores none for an unused provider, so
/// running it again at every start finds nothing more to do. An empty default
/// clears nothing.
pub async fn clear_unused_default_images(
    pool: &SqlitePool,
    docker_default: &str,
    tart_default: &str,
) -> Result<u64> {
    let mut transaction = pool.begin().await?;
    let mut changed = 0;
    // A pool always uses its `provider`, so no pool has both images cleared
    // and the two counts add up to pools.
    for (statement, kind, default) in [
        (
            "UPDATE runner_pools SET tart_image=''
              WHERE tart_image=? AND provider<>?
                AND NOT EXISTS (SELECT 1 FROM json_each(runner_pools.providers) WHERE value=?)",
            "tart",
            tart_default,
        ),
        (
            "UPDATE runner_pools SET docker_image=''
              WHERE docker_image=? AND provider<>?
                AND NOT EXISTS (SELECT 1 FROM json_each(runner_pools.providers) WHERE value=?)",
            "docker",
            docker_default,
        ),
    ] {
        if default.is_empty() {
            continue;
        }
        changed += sqlx::query(statement)
            .bind(default)
            .bind(kind)
            .bind(kind)
            .execute(&mut *transaction)
            .await?
            .rows_affected();
    }
    transaction.commit().await?;
    Ok(changed)
}

pub fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| {
            i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
        })
}

pub async fn associate_runner_with_job(
    database: &SqlitePool,
    job_id: i64,
    status: &str,
    github_runner_id: Option<i64>,
    runner_name: Option<&str>,
    now: i64,
) -> std::result::Result<Option<(String, String)>, sqlx::Error> {
    let Some(runner_name) = runner_name else {
        return Ok(None);
    };
    match status {
        "in_progress" => {
            sqlx::query(
                r#"UPDATE runners SET busy=1,status='busy',current_job_id=?,last_job_id=?,
                   github_runner_id=COALESCE(github_runner_id,?),
                   last_heartbeat_at=?,updated_at=? WHERE name=? AND deleted_at IS NULL"#,
            )
            .bind(job_id)
            .bind(job_id)
            .bind(github_runner_id)
            .bind(now)
            .bind(now)
            .bind(runner_name)
            .execute(database)
            .await?;
        }
        "completed" => {
            sqlx::query(
                r#"UPDATE runners SET busy=0,status='online',current_job_id=NULL,last_job_id=?,
                   github_runner_id=COALESCE(github_runner_id,?),
                   last_heartbeat_at=?,updated_at=? WHERE name=? AND deleted_at IS NULL"#,
            )
            .bind(job_id)
            .bind(github_runner_id)
            .bind(now)
            .bind(now)
            .bind(runner_name)
            .execute(database)
            .await?;
        }
        _ => {}
    }
    Ok(
        sqlx::query("SELECT id,pool_id FROM runners WHERE name=? AND deleted_at IS NULL")
            .bind(runner_name)
            .fetch_optional(database)
            .await?
            .map(|row| (row.get("id"), row.get("pool_id"))),
    )
}

/// Records that GitHub reported job `job_id` at `now` (`workflow_job_sync`),
/// with its run attempt when GitHub gave one; an attempt already known is kept
/// otherwise. Called wherever a job's status is written from GitHub's word.
pub async fn record_job_report<'e, E>(
    executor: E,
    job_id: i64,
    run_attempt: Option<i64>,
    now: i64,
) -> std::result::Result<(), sqlx::Error>
where
    E: sqlx::SqliteExecutor<'e>,
{
    sqlx::query(
        r#"INSERT INTO workflow_job_sync (job_id,run_attempt,confirmed_at) VALUES (?,?,?)
           ON CONFLICT(job_id) DO UPDATE SET
             run_attempt=COALESCE(excluded.run_attempt,workflow_job_sync.run_attempt),
             confirmed_at=excluded.confirmed_at"#,
    )
    .bind(job_id)
    .bind(run_attempt)
    .bind(now)
    .execute(executor)
    .await?;
    Ok(())
}

/// Finishes the open jobs of `run_id` that belong to an earlier attempt than
/// the newest one known here (the run's own `run_attempt`, or a job of a
/// later attempt, whichever is higher). Returns how many it finished.
///
/// GitHub re-runs a run only once it has completed, and the new attempt keeps
/// the run id, so an earlier attempt's job that is still `queued`,
/// `waiting` or `in_progress` here is one whose completion was missed. It
/// can never run, yet it would count as queued for as long as the new attempt
/// keeps the run unfinished. Its outcome is not known here, so a conclusion
/// already recorded is kept and none is made up: the next poll lists every
/// attempt's jobs and records the real one, and if the run is not polled
/// again the reconciler's job check asks GitHub for it. When GitHub last
/// reported the job is left alone, since GitHub did not say so. Jobs whose
/// attempt is unknown (recorded before attempts were) are left to the
/// reconciler's job check.
pub async fn finish_earlier_attempts<'e, E>(
    executor: E,
    run_id: i64,
    now: i64,
) -> std::result::Result<u64, sqlx::Error>
where
    E: sqlx::SqliteExecutor<'e>,
{
    Ok(sqlx::query(
        r#"UPDATE workflow_jobs
              SET status='completed',completed_at=COALESCE(completed_at,?),updated_at=?
            WHERE run_id=? AND status<>'completed' AND id IN (
              SELECT sync.job_id FROM workflow_job_sync sync
                JOIN workflow_jobs job ON job.id=sync.job_id
               WHERE job.run_id=? AND sync.run_attempt < MAX(
                 COALESCE((SELECT run.run_attempt FROM workflow_runs run WHERE run.id=?),1),
                 COALESCE((SELECT MAX(later.run_attempt) FROM workflow_job_sync later
                   JOIN workflow_jobs later_job ON later_job.id=later.job_id
                  WHERE later_job.run_id=?),1)))"#,
    )
    .bind(now)
    .bind(now)
    .bind(run_id)
    .bind(run_id)
    .bind(run_id)
    .bind(run_id)
    .execute(executor)
    .await?
    .rows_affected())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::{Connection as _, Executor as _, SqliteConnection};

    /// Everything in a database: its settings, its schema and every row.
    /// When a migration ran, how long it took, and the time it wrote into a
    /// setting are not compared.
    async fn contents(pool: &SqlitePool) -> Result<Vec<String>> {
        let mut found = Vec::new();
        for setting in [
            "application_id",
            "auto_vacuum",
            "encoding",
            "journal_mode",
            "page_size",
            "user_version",
        ] {
            let value: String = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                "SELECT CAST({setting} AS TEXT) FROM pragma_{setting}"
            )))
            .fetch_one(pool)
            .await?;
            found.push(format!("{setting}={value}"));
        }
        let schema: Vec<String> = sqlx::query_scalar(
            "SELECT type||' '||name||' '||rootpage||' '||COALESCE(sql,'') FROM sqlite_master ORDER BY type,name",
        )
        .fetch_all(pool)
        .await?;
        let tables: Vec<String> = sqlx::query_scalar(
            "SELECT name FROM sqlite_master WHERE type='table' AND sql NOT LIKE 'CREATE VIRTUAL%' ORDER BY name",
        )
        .fetch_all(pool)
        .await?;
        for table in tables {
            let columns: String = sqlx::query_scalar(
                r#"SELECT group_concat('quote("'||name||'")', '||''|''||') FROM pragma_table_info(?)
                    WHERE name NOT IN ('installed_on','execution_time')
                      AND NOT (? = 'settings' AND name='updated_at')"#,
            )
            .bind(&table)
            .bind(&table)
            .fetch_one(pool)
            .await?;
            let rows: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                r#"SELECT {columns} FROM "{table}" ORDER BY 1"#
            )))
            .fetch_all(pool)
            .await?;
            found.extend(rows.into_iter().map(|row| format!("{table}: {row}")));
        }
        found.extend(schema);
        Ok(found)
    }

    /// Tests open a copy of a database this process migrated once, so the copy
    /// must be what the migrations make.
    #[tokio::test]
    async fn a_new_database_in_a_test_is_a_copy_equal_to_a_migrated_one() -> Result<()> {
        let directory = tempfile::Builder::new()
            .prefix("gridops-db-test-")
            .tempdir()?;
        let migrated = open(&directory.path().join("migrated.sqlite")).await?;
        let expected = contents(&migrated).await?;
        assert!(expected.len() > 200, "{} entries", expected.len());
        let ran = "SELECT group_concat(installed_on||' '||execution_time) FROM _sqlx_migrations";
        let mut runs = Vec::new();
        for name in ["one.sqlite", "new/folder/two.sqlite"] {
            let pool = connect_database_path(&directory.path().join(name)).await?;
            let found = contents(&pool).await?;
            for (found, expected) in found.iter().zip(&expected) {
                assert_eq!(found, expected, "{name}");
            }
            assert_eq!(found.len(), expected.len(), "{name}");
            runs.push(
                sqlx::query_scalar::<_, String>(ran)
                    .fetch_one(&pool)
                    .await?,
            );
            // What one database gets is in no other.
            sqlx::query("INSERT INTO settings (key,value,updated_at) VALUES ('copied','1',1)")
                .execute(&pool)
                .await?;
            pool.close().await;
        }
        assert_eq!(runs[0], runs[1], "the migrations ran once for both");
        let again = connect_database_path(&directory.path().join("one.sqlite")).await?;
        let kept: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM settings WHERE key='copied'")
            .fetch_one(&again)
            .await?;
        assert_eq!(kept, 1, "a database that exists is opened, not replaced");
        again.close().await;
        migrated.close().await;
        Ok(())
    }

    #[tokio::test]
    async fn fresh_database_applies_every_migration() -> Result<()> {
        let directory_temp = tempfile::Builder::new()
            .prefix("gridops-db-test-")
            .tempdir()?;
        let directory = directory_temp.path().to_path_buf();
        let path = directory.join("gridops.sqlite");
        let pool = open(&path).await?;
        let tables = sqlx::query(
            "SELECT COUNT(*) AS count FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' AND name != '_sqlx_migrations'",
        )
        .fetch_one(&pool)
        .await?
        .get::<i64, _>("count");
        assert_eq!(tables, 84);
        // #344: the daily cache-gate scan's latest result per repository.
        assert!(table_exists(&pool, "cache_gate_scans").await?);
        assert!(table_exists(&pool, "cache_gate_findings").await?);
        // #259: the fleet placements still to finish, and the sweep that
        // queues those that ended before the queue existed.
        assert!(table_exists(&pool, "placement_finish_queue").await?);
        assert!(table_exists(&pool, "placement_finish_sweep").await?);
        // #477: the platforms that wait for room, and the machine held for one.
        assert!(table_exists(&pool, "fleet_room_waits").await?);
        // A rebuild of `workload_placements` or `runners` would drop these
        // without an error, and ended placements would never be finished.
        let triggers: Vec<String> = sqlx::query_scalar(
            "SELECT name FROM sqlite_master WHERE type='trigger' AND sql LIKE '%placement_finish_queue%'
              ORDER BY name",
        )
        .fetch_all(&pool)
        .await?;
        assert_eq!(
            triggers,
            [
                "runners_queue_finish_on_return",
                "workload_placements_queue_finish_on_end",
                "workload_placements_queue_finish_on_insert",
                "workload_placements_unqueue_finish_on_resume",
            ]
        );
        assert!(table_exists(&pool, "workflow_job_sync").await?);
        assert!(table_exists(&pool, "runner_pool_waits").await?);
        assert!(table_exists(&pool, "runner_pool_exclusive_labels").await?);
        assert!(table_exists(&pool, "fleet_hosts").await?);
        assert!(table_exists(&pool, "api_tokens").await?);
        assert!(table_exists(&pool, "fleet_operations").await?);
        assert!(table_exists(&pool, "capacity_allocations").await?);
        assert!(table_exists(&pool, "fleet_output_streams").await?);
        assert!(table_exists(&pool, "runner_pool_installations").await?);
        assert!(table_exists(&pool, "ai_connections").await?);
        assert!(table_exists(&pool, "agent_runs").await?);
        assert!(table_exists(&pool, "agent_run_events").await?);
        assert!(table_exists(&pool, "bitbucket_connections").await?);
        assert!(table_exists(&pool, "runner_pool_bitbucket_connections").await?);
        assert!(table_exists(&pool, "gitlab_connections").await?);
        assert!(table_exists(&pool, "runner_pool_gitlab_connections").await?);
        assert!(table_exists(&pool, "gitlab_jobs").await?);
        assert!(table_exists(&pool, "runner_pool_priority_repositories").await?);
        assert!(table_exists(&pool, "reconciler_passes").await?);
        let columns = sqlx::query("PRAGMA table_info(runner_pools)")
            .fetch_all(&pool)
            .await?;
        assert!(
            columns
                .iter()
                .any(|row| { row.get::<String, _>("name") == "autoscaling_enabled" })
        );
        assert!(
            columns
                .iter()
                .any(|row| row.get::<String, _>("name") == "provision_circuit_open")
        );
        let runner_columns = sqlx::query("PRAGMA table_info(runners)")
            .fetch_all(&pool)
            .await?;
        assert!(
            runner_columns
                .iter()
                .any(|row| row.get::<String, _>("name") == "last_job_id")
        );
        assert!(
            runner_columns
                .iter()
                .any(|row| row.get::<String, _>("name") == "configuration_version")
        );
        assert!(
            runner_columns
                .iter()
                .any(|row| row.get::<String, _>("name") == "target_repository_id")
        );
        assert!(
            columns
                .iter()
                .any(|row| row.get::<String, _>("name") == "configuration_version")
        );
        let user_columns = sqlx::query("PRAGMA table_info(users)")
            .fetch_all(&pool)
            .await?;
        assert!(
            user_columns
                .iter()
                .any(|row| row.get::<String, _>("name") == "role")
        );
        sqlx::raw_sql(
            r#"
            INSERT INTO installations (id,account_id,account_login,account_type,target_type,repository_selection,created_at,updated_at)
              VALUES (1,1,'iamngoni','User','User','selected',1,1);
            INSERT INTO repositories (id,installation_id,owner,name,full_name,private,default_branch,html_url,last_synced_at,created_at,updated_at)
              VALUES
                (10,1,'iamngoni','gridops','iamngoni/gridops',0,'master','https://github.com/iamngoni/gridops',1,1,1),
                (11,1,'iamngoni','tgpatcher','iamngoni/tgpatcher',1,'main','https://github.com/iamngoni/tgpatcher',1,1,1);
            INSERT INTO runner_pools (id,installation_id,name,scope,labels,image,created_at,updated_at)
              VALUES ('pool-1',1,'homelab','repository','["homelab"]','runner:latest',1,1);
            INSERT INTO runner_pool_repositories (pool_id,repository_id,created_at)
              VALUES ('pool-1',10,1),('pool-1',11,1);
            INSERT INTO runners (id,pool_id,target_repository_id,github_runner_id,name,created_at,updated_at)
              VALUES
                ('runner-1','pool-1',10,61,'homelab-gridops',1,1),
                ('runner-2','pool-1',11,61,'homelab-tgpatcher',1,1);
            "#,
        )
        .execute(&pool)
        .await?;
        let shared_github_id =
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM runners WHERE github_runner_id=61")
                .fetch_one(&pool)
                .await?;
        assert_eq!(shared_github_id, 2);
        pool.close().await;
        directory_temp.close()?;
        Ok(())
    }

    #[tokio::test]
    async fn complete_drizzle_schema_is_adopted_without_losing_data() -> Result<()> {
        let directory_temp = tempfile::Builder::new()
            .prefix("gridops-legacy-db-test-")
            .tempdir()?;
        let directory = directory_temp.path().to_path_buf();
        let path = directory.join("gridops.sqlite");
        let options = SqliteConnectOptions::from_str(&format!("sqlite://{}", path.display()))?
            .create_if_missing(true);
        let mut connection = SqliteConnection::connect_with(&options).await?;
        connection
            .execute(sqlx::raw_sql(include_str!(
                "../../../migrations/0001_initial.sql"
            )))
            .await?;
        connection
            .execute(sqlx::raw_sql(include_str!(
                "../../../migrations/0002_runner_group.sql"
            )))
            .await?;
        connection
            .execute(sqlx::raw_sql(include_str!(
                "../../../migrations/0003_autoscaling.sql"
            )))
            .await?;
        connection
            .execute(
                "CREATE TABLE __drizzle_migrations (id INTEGER PRIMARY KEY, hash TEXT NOT NULL, created_at INTEGER)",
            )
            .await?;
        connection
            .execute(
                "INSERT INTO settings (key, value, updated_at) VALUES ('legacy', 'preserved', 1)",
            )
            .await?;
        connection
            .execute(
                "INSERT INTO users (id,github_id,login,access_token,last_login_at,created_at,updated_at) VALUES ('legacy-user',1,'octocat','sealed',1,1,1)",
            )
            .await?;
        connection.close().await?;

        let pool = connect_database_path(&path).await?;
        let migration_count = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM _sqlx_migrations")
            .fetch_one(&pool)
            .await?;
        let preserved =
            sqlx::query_scalar::<_, String>("SELECT value FROM settings WHERE key = 'legacy'")
                .fetch_one(&pool)
                .await?;
        let migrated_role =
            sqlx::query_scalar::<_, String>("SELECT role FROM users WHERE id='legacy-user'")
                .fetch_one(&pool)
                .await?;
        assert_eq!(migration_count, i64::try_from(MIGRATOR.migrations.len())?);
        assert_eq!(preserved, "preserved");
        assert_eq!(migrated_role, "admin");
        pool.close().await;
        directory_temp.close()?;
        Ok(())
    }
}
