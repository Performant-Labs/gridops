//! Which fleet runner gives up its place to fleet work that waits (#405): one
//! that has listened for jobs for the whole grace period and has none, never
//! one that is still connecting or has accepted a job.
//!
//! As whole reconciler passes over the real database file, with the fleet
//! machine of `gitlab_lifecycle_tests::Fleet` and the stand-in GitHub of
//! `start_tests`, which here also says how a single runner is. The tests named
//! A, B and F are the runners of the same letters in the issue.
//!
//! Two clocks run here, and [`wait`] moves both: the times in the database, and
//! `tokio`'s, which is what the reconciler measures "listening since" on.

mod unanswered_runners;
mod unconfirmed_removals;

use super::*;
use gitlab_lifecycle_tests::Fleet;
use gridops_core::fleet::{CiTarget, ExternalId, PlacementId, targets, warm_runner};
use start_tests::{GitHubRegistrations, PASS_LIMIT, Setup};
use std::sync::{MutexGuard, PoisonError};

const MINUTE: i64 = 60_000;

/// Runs `statements` (SQL) on the database.
pub(crate) async fn sql(database: &SqlitePool, statements: &str) -> Result<()> {
    sqlx::raw_sql(sqlx::AssertSqlSafe(statements.to_owned()))
        .execute(database)
        .await?;
    Ok(())
}

/// Lets `minutes` pass for everything recorded about pools, runs, jobs and
/// runners: every time in those tables moves that far into the past.
pub(crate) async fn later(database: &SqlitePool, minutes: i64) -> Result<()> {
    let columns: Vec<(String, String)> = sqlx::query_as(
        r"SELECT t.name,c.name FROM sqlite_master t JOIN pragma_table_info(t.name) c
           WHERE t.type='table' AND (t.name LIKE 'runner%' OR t.name LIKE 'workflow%')
             AND c.name LIKE '%\_at' ESCAPE '\'",
    )
    .fetch_all(database)
    .await?;
    for (table, column) in columns {
        sql(
            database,
            &format!(
                "UPDATE {table} SET {column}={column}-{} WHERE typeof({column})='integer'",
                minutes * MINUTE
            ),
        )
        .await?;
    }
    Ok(())
}

/// Repositories 10 and 11 of the pools' organization, and 20 of another one.
const REPOSITORIES: &str = "INSERT INTO installations (id,account_id,account_login,account_type,target_type,repository_selection,created_at,updated_at)
      VALUES (2,2,'other-org','Organization','Organization','all',1,1);
    INSERT INTO repositories (id,installation_id,owner,name,full_name,private,default_branch,html_url,last_synced_at,created_at,updated_at)
      VALUES (10,1,'octo-org','app','octo-org/app',0,'main','https://github.com/octo-org/app',1,1,1),
             (11,1,'octo-org','web','octo-org/web',0,'main','https://github.com/octo-org/web',1,1,1),
             (20,2,'other-org','tool','other-org/tool',0,'main','https://github.com/other-org/tool',1,1,1);";

/// Run `id` of `repository`, not finished, with one queued job of the same id
/// that asks for `labels`.
fn queued_job(id: i64, repository: i64, labels: &str) -> String {
    format!(
        "INSERT INTO workflow_runs (id,repository_id,workflow_name,run_number,event,status,head_sha,html_url,github_created_at,github_updated_at,created_at,updated_at)
           VALUES ({id},{repository},'CI',1,'push','in_progress','abc','https://github.com/octo-org/app/actions/runs/{id}',1,1,1,1);
         INSERT INTO workflow_jobs (id,run_id,name,status,labels,html_url,created_at,updated_at)
           VALUES ({id},{id},'job-{id}','queued','{labels}','https://github.com/octo-org/app/actions/runs/{id}/job/{id}',1,1);"
    )
}

/// The job has started on the runner called `name`, as the `in_progress` event
/// is stored, before the runner's own row says it is busy.
async fn job_started_on(database: &SqlitePool, job: i64, name: &str) -> Result<()> {
    sqlx::query("UPDATE workflow_jobs SET status='in_progress',runner_name=?,started_at=updated_at WHERE id=?")
        .bind(name)
        .bind(job)
        .execute(database)
        .await?;
    Ok(())
}

async fn job_completed(database: &SqlitePool, job: i64) -> Result<()> {
    sqlx::query("UPDATE workflow_jobs SET status='completed',conclusion='success',completed_at=updated_at WHERE id=?")
        .bind(job)
        .execute(database)
        .await?;
    Ok(())
}

/// Lets `minutes` pass, in the database and on `tokio`'s clock.
async fn wait(database: &SqlitePool, minutes: u64) -> Result<()> {
    later(database, i64::try_from(minutes)?).await?;
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(minutes * 60)).await;
    tokio::time::resume();
    Ok(())
}

/// A runner of the pool, as its row has it.
#[derive(Clone, Debug, FromRow)]
struct Listed {
    id: String,
    name: String,
    /// Where GitHub keeps it.
    path: String,
    in_service: bool,
}

async fn runner(database: &SqlitePool, id: &str) -> Result<Listed> {
    sqlx::query_as(
        "SELECT r.id,r.name,
                CASE WHEN repo.id IS NULL THEN '/orgs/octo-org' ELSE '/repos/'||repo.full_name END
                  ||'/actions/runners/'||COALESCE(r.github_runner_id,'none') AS path,
                r.deleted_at IS NULL AND r.status NOT IN ('failed','deleted') AS in_service
           FROM runners r LEFT JOIN repositories repo ON repo.id=r.target_repository_id WHERE r.id=?",
    )
    .bind(id)
    .fetch_one(database)
    .await
    .context("the runner's row")
}

fn locked<T>(mutex: &std::sync::Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// GitHub shows `runner` as `status` and `busy` from now on.
fn shows(github: &GitHubRegistrations, runner: &Listed, status: &str, busy: bool) {
    let id = runner
        .path
        .rsplit('/')
        .next()
        .and_then(|id| id.parse::<i64>().ok());
    locked(&github.runner_answers).insert(
        runner.path.clone(),
        (
            200,
            json!({ "id": id, "name": runner.name, "os": "Linux", "status": status, "busy": busy, "labels": [] }),
        ),
    );
}

/// The machine is full: it has room for exactly the runners it runs, while the
/// pool may have fifteen, so from [`Full::let_work_wait`] on the pool always has
/// fleet work waiting.
struct Full {
    fleet: Fleet,
    /// The runners it runs, longest running first, two minutes apart; the
    /// newest came online three minutes ago.
    runners: Vec<Listed>,
    placements: Vec<PlacementId>,
}

impl Full {
    async fn new(count: usize) -> Result<Self> {
        let fleet = Fleet::github().await?;
        let database = &fleet.setup.app.database;
        sql(
            database,
            &format!(
                "{REPOSITORIES} UPDATE runner_pools SET max_count=15 WHERE id='pool-gh';
                 UPDATE host_resource_domains SET cpu_millis={};",
                count * 1_000
            ),
        )
        .await?;
        let (mut runners, mut placements) = (Vec::new(), Vec::new());
        for wanted in 1..=count {
            want(database, wanted).await?;
            let (id, placement) = fleet.running().await?;
            runners.push(runner(database, &id).await?);
            placements.push(placement);
        }
        let full = Self {
            fleet,
            runners,
            placements,
        };
        full.age().await?;
        Ok(full)
    }

    async fn age(&self) -> Result<()> {
        for (behind, runner) in self.runners.iter().rev().enumerate() {
            self.online_for(runner, 3 + 2 * i64::try_from(behind)?)
                .await?;
        }
        Ok(())
    }

    fn database(&self) -> &SqlitePool {
        &self.fleet.setup.app.database
    }

    fn github(&self) -> &GitHubRegistrations {
        &self.fleet.setup.github_registrations
    }

    /// The machine reported the runner's container running `minutes` ago, and
    /// nothing has happened to its row since.
    async fn online_for(&self, runner: &Listed, minutes: i64) -> Result<()> {
        let at = now_millis() - minutes * MINUTE;
        sqlx::query("UPDATE runners SET registered_at=?,updated_at=? WHERE id=?")
            .bind(at)
            .bind(at)
            .bind(&runner.id)
            .execute(self.database())
            .await?;
        Ok(())
    }

    /// Two more runners are wanted than the machine has room for, and their
    /// requests wait, and so does that of a job of another pool, which none of
    /// the runners could take. The pass that makes them finds the runners just
    /// started, so it takes none.
    async fn let_work_wait(&self) -> Result<()> {
        for runner in &self.runners {
            self.online_for(runner, 0).await?;
        }
        want(self.database(), self.runners.len() + 2).await?;
        a_job_of_another_pool_waits(self.database()).await?;
        self.fleet.pass().await?;
        let waiting: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM workload_intents WHERE pool_id='pool-gh' AND status='queued'",
        )
        .fetch_one(self.database())
        .await?;
        anyhow::ensure!(waiting == 2, "{waiting} start requests wait, not 2");
        let waiting: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM workload_intents WHERE pool_id='pool-two' AND status='queued'",
        )
        .fetch_one(self.database())
        .await?;
        anyhow::ensure!(waiting >= 1, "no request of the other pool waits");
        self.age().await
    }

    /// Which of the machine's runners are in service after a pass, by index.
    async fn after_a_pass(&self) -> Result<Vec<usize>> {
        self.fleet.pass().await?;
        self.in_service().await
    }

    async fn in_service(&self) -> Result<Vec<usize>> {
        let mut left = Vec::new();
        for (index, listed) in self.runners.iter().enumerate() {
            if runner(self.database(), &listed.id).await?.in_service {
                left.push(index);
            }
        }
        Ok(left)
    }

    /// The registrations GitHub was asked to remove.
    fn removals(&self) -> Vec<String> {
        locked(&self.fleet.setup.github_removals).clone()
    }

    async fn finish(self) -> Result<()> {
        self.fleet.finish().await
    }
}

/// A second pool on the machine, `pool-two`, for `other-label`.
pub(crate) async fn add_a_pool(database: &SqlitePool) -> Result<()> {
    sql(
        database,
        r#"INSERT INTO runner_pools (id,installation_id,name,scope,image,provider,providers,labels,docker_image,tart_image,desired_count,min_count,max_count,idle_timeout_minutes,autoscaling_enabled,created_at,updated_at)
             VALUES ('pool-two',1,'pool-two','organization','runner:latest','docker','["docker"]','["other-label"]','runner:latest','',0,0,5,1440,1,20,20)"#,
    )
    .await?;
    let target = gridops_core::fleet::targets::pool_targets(database, "pool-two")
        .await?
        .into_iter()
        .next()
        .context("pool-two has an organization fleet target")?;
    sql(
        database,
        &format!(
            "INSERT INTO pool_execution_profiles (id,pool_id,name,revision,enabled,runtime_kind,execution_os,architecture,mode,
                 requires_docker_socket,all_authorized_hosts,image,labels_json,cpu_millis,memory_mib,disk_bytes,placement,created_at,updated_at)
               SELECT 'c1000000-0000-4000-8000-000000000002','pool-two',name,revision,enabled,runtime_kind,execution_os,architecture,mode,
                 requires_docker_socket,all_authorized_hosts,image,labels_json,cpu_millis,memory_mib,disk_bytes,placement,2,2
                 FROM pool_execution_profiles WHERE pool_id='pool-gh' ORDER BY id LIMIT 1;
             INSERT INTO profile_ci_targets (profile_id,target_id,enabled)
               VALUES ('c1000000-0000-4000-8000-000000000002','{target}',1);"
        ),
    )
    .await
}

/// Another pool of the machine, `pool-two`, with a job that waits for it: a job
/// the pool's own runners cannot take, so a start request has a job behind it
/// and an idle runner of `pool-gh` may give its place (#405).
pub(crate) async fn a_job_of_another_pool_waits(database: &SqlitePool) -> Result<()> {
    add_a_pool(database).await?;
    let queued = now_millis() - MINUTE;
    sql(
        database,
        &format!(
            r#"INSERT INTO workflow_runs (id,repository_id,workflow_name,run_number,event,status,head_branch,head_sha,html_url,github_created_at,github_updated_at,created_at,updated_at)
                 VALUES (900,10,'CI',1,'pull_request','in_progress','topic','abc','https://github.com/octo-org/app/actions/runs/900',{queued},{queued},{queued},{queued});
               INSERT INTO workflow_jobs (id,run_id,name,status,labels,html_url,created_at,updated_at)
                 VALUES (9000,900,'job-9000','queued','["other-label"]','https://github.com/octo-org/app/actions/runs/900/job/9000',{queued},{queued});"#
        ),
    )
    .await
}

async fn want(database: &SqlitePool, runners: usize) -> Result<()> {
    sql(
        database,
        &format!(
            "UPDATE runner_pools SET min_count={runners},desired_count={runners} WHERE id='pool-gh'"
        ),
    )
    .await
}

// ---------------------------------------------------------------------------
// When it may be taken
// ---------------------------------------------------------------------------

/// The issue's runner A: started minutes ago, its connection to GitHub timed
/// out and it tries again. It is kept while GitHub does not show it online, and
/// then for the whole grace period from when a pass first saw it online. Then
/// it is really idle: it is removed, and the work that waited gets its place.
/// A runner of an organization and one of a repository are each asked about
/// where they are registered.
#[tokio::test]
async fn a_slow_connection_is_not_idle_time_and_an_idle_runner_makes_room() -> Result<()> {
    for repository in [None, Some(10)] {
        let mut full = Full::new(1).await?;
        let id = full.runners[0].id.clone();
        sqlx::query("UPDATE runners SET target_repository_id=? WHERE id=?")
            .bind(repository)
            .bind(&id)
            .execute(full.database())
            .await?;
        full.runners[0] = runner(full.database(), &id).await?;
        let connecting = full.runners[0].clone();
        full.let_work_wait().await?;
        let what = format!("repository: {repository:?}");

        shows(full.github(), &connecting, "offline", false);
        assert_eq!(full.after_a_pass().await?, [0], "3 minutes in; {what}");
        wait(full.database(), 3).await?;
        assert_eq!(full.after_a_pass().await?, [0], "6 minutes in; {what}");

        shows(full.github(), &connecting, "online", false);
        assert_eq!(full.after_a_pass().await?, [0], "just connected; {what}");
        wait(full.database(), 1).await?;
        assert_eq!(
            full.after_a_pass().await?,
            [0],
            "listening for a minute; {what}"
        );
        assert_eq!(full.removals(), Vec::<String>::new(), "{what}");

        wait(full.database(), 2).await?;
        assert_eq!(
            full.after_a_pass().await?,
            Vec::<usize>::new(),
            "idle for 3 minutes; {what}"
        );
        assert_eq!(full.removals(), [connecting.path], "{what}");
        full.fleet.pass().await?;
        full.fleet.cleaned(full.placements[0]).await?;
        full.fleet.pass().await?;
        assert_ne!(
            full.fleet.newest().await?.0,
            id,
            "the waiting runner got no place; {what}"
        );
        full.finish().await?;
    }
    Ok(())
}

/// A runner that loses its connection is connecting again: what it listened
/// before does not count.
#[tokio::test]
async fn a_lost_connection_starts_the_grace_period_again() -> Result<()> {
    let full = Full::new(1).await?;
    full.let_work_wait().await?;
    for (status, minutes, when) in [
        ("online", 0, "first seen listening"),
        ("offline", 1, "connection lost"),
        ("online", 1, "connected again"),
        ("online", 1, "listening for a minute since"),
    ] {
        wait(full.database(), minutes).await?;
        shows(full.github(), &full.runners[0], status, false);
        assert_eq!(full.after_a_pass().await?, [0], "{when}");
    }
    wait(full.database(), 2).await?;
    assert_eq!(full.after_a_pass().await?, Vec::<usize>::new());
    full.finish().await
}

/// A runner GitHub never shows online does not hold its place for ever: past
/// the registration limit (ten minutes from when it came online) it is taken
/// like an idle one. Like an idle one, only while other fleet work waits:
/// without any, GitHub is not even asked.
#[tokio::test]
async fn a_runner_that_never_connects_is_taken_only_past_the_registration_limit() -> Result<()> {
    let full = Full::new(1).await?;
    let lost = &full.runners[0];
    shows(full.github(), lost, "offline", false);
    full.online_for(lost, 11).await?;
    assert_eq!(full.after_a_pass().await?, [0], "nothing waits");
    assert_eq!(*locked(&full.github().runners_asked), Vec::<String>::new());

    full.online_for(lost, 9).await?;
    full.let_work_wait().await?;
    assert_eq!(full.after_a_pass().await?, [0], "before the limit");
    full.online_for(lost, 11).await?;
    seconds_pass(61).await;
    assert_eq!(
        full.after_a_pass().await?,
        [0],
        "past the limit, but first seen just now: a restart forgets what was seen"
    );
    wait(full.database(), 3).await?;
    assert_eq!(
        full.after_a_pass().await?,
        Vec::<usize>::new(),
        "past the limit, and seen offline for the grace period"
    );
    full.finish().await
}

/// GitHub answering 404 for a runner means it does not know it: it is offline
/// like one that never connected, not an error that keeps it for ever. Any
/// other failure keeps the runner (above).
#[tokio::test]
async fn a_runner_github_does_not_know_counts_as_offline() -> Result<()> {
    let full = Full::new(1).await?;
    // No answer is set for the runner: the stand-in says 404.
    full.let_work_wait().await?;
    full.online_for(&full.runners[0], 11).await?;
    assert_eq!(full.after_a_pass().await?, [0], "first seen just now");
    wait(full.database(), 3).await?;
    assert_eq!(
        full.after_a_pass().await?,
        Vec::<usize>::new(),
        "unknown to GitHub past the registration limit"
    );
    full.finish().await
}

/// A runner that has run for less than the registration limit stays, however
/// GitHub shows it.
#[tokio::test]
async fn a_young_runner_github_does_not_know_stays() -> Result<()> {
    let full = Full::new(1).await?;
    full.let_work_wait().await?;
    full.online_for(&full.runners[0], 4).await?;
    for round in 1..=3 {
        wait(full.database(), 1).await?;
        seconds_pass(61).await;
        assert_eq!(
            full.after_a_pass().await?,
            [0],
            "round {round}, running for less than 10 minutes"
        );
    }
    full.finish().await
}

/// A runner that has no GitHub id yet, as a persistent one before its first
/// job, is looked up by name, inside the same limits.
#[tokio::test]
async fn a_runner_without_a_github_id_is_looked_up_by_name() -> Result<()> {
    let full = Full::new(1).await?;
    let name = full.runners[0].name.clone();
    sql(
        full.database(),
        "UPDATE runners SET github_runner_id=NULL WHERE status='online'",
    )
    .await?;
    locked(&full.github().listed_runners)
        .push(json!({ "id": 900, "name": name, "status": "online", "busy": false }));
    full.let_work_wait().await?;
    assert_eq!(full.after_a_pass().await?, [0], "first seen listening");
    // GitHub says it is busy: kept, however long.
    locked(&full.github().listed_runners)[0] =
        json!({ "id": 900, "name": name, "status": "online", "busy": true });
    seconds_pass(61).await;
    wait(full.database(), 3).await?;
    assert_eq!(full.after_a_pass().await?, [0], "busy");
    locked(&full.github().listed_runners)[0] =
        json!({ "id": 900, "name": name, "status": "online", "busy": false });
    seconds_pass(61).await;
    assert_eq!(full.after_a_pass().await?, [0], "idle again, first seen so");
    wait(full.database(), 3).await?;
    assert_eq!(
        full.after_a_pass().await?,
        Vec::<usize>::new(),
        "listening for the grace period"
    );
    full.finish().await
}

/// A runner that listened may have accepted a job just before it lost its
/// connection, so it is not taken as soon as it is offline, however long it has
/// run: only once passes have seen it offline for the registration limit.
#[tokio::test]
async fn a_runner_that_lost_its_connection_is_taken_only_after_the_limit_offline() -> Result<()> {
    let full = Full::new(1).await?;
    let lost = &full.runners[0];
    full.let_work_wait().await?;
    shows(full.github(), lost, "online", false);
    assert_eq!(full.after_a_pass().await?, [0], "first seen listening");
    wait(full.database(), 1).await?;
    shows(full.github(), lost, "offline", false);
    assert_eq!(full.after_a_pass().await?, [0], "connection lost");
    wait(full.database(), 8).await?;
    assert_eq!(
        full.after_a_pass().await?,
        [0],
        "running for more than the limit, offline for less"
    );
    wait(full.database(), 3).await?;
    assert_eq!(
        full.after_a_pass().await?,
        Vec::<usize>::new(),
        "offline for more than the limit"
    );
    full.finish().await
}

/// Without an answer from GitHub nobody knows whether the runner listens or has
/// a job, so it is kept: GitHub fails (then also past the registration limit;
/// only a 404 means "not there"), or there are no credentials to ask with.
#[tokio::test]
async fn a_runner_github_cannot_be_asked_about_is_kept() -> Result<()> {
    for reason in ["GitHub fails", "no credentials"] {
        let full = Full::new(1).await?;
        shows(full.github(), &full.runners[0], "online", false);
        match reason {
            "GitHub fails" => {
                locked(&full.github().runner_answers).insert(
                    full.runners[0].path.clone(),
                    (500, json!({ "message": "Server Error" })),
                );
            }
            _ => sql(full.database(), "DELETE FROM runtime_secrets").await?,
        }
        full.let_work_wait().await?;
        assert_eq!(full.after_a_pass().await?, [0], "{reason}");
        wait(full.database(), 4).await?;
        assert_eq!(full.after_a_pass().await?, [0], "{reason}, 4 minutes on");
        if reason == "GitHub fails" {
            wait(full.database(), 5).await?;
            assert_eq!(full.after_a_pass().await?, [0], "{reason}, past the limit");
        }
        full.finish().await?;
    }
    Ok(())
}

/// The longest running runner is still connecting; the one behind it is idle
/// and is found.
#[tokio::test]
async fn a_connecting_runner_does_not_hide_an_idle_one_behind_it() -> Result<()> {
    let full = Full::new(2).await?;
    shows(full.github(), &full.runners[0], "offline", false);
    shows(full.github(), &full.runners[1], "online", false);
    full.let_work_wait().await?;
    assert_eq!(full.after_a_pass().await?, [0, 1], "neither is known idle");
    wait(full.database(), 3).await?;
    assert_eq!(full.after_a_pass().await?, [0]);
    full.finish().await
}

/// GitHub is asked about few runners: at most eight in one pass, those asked
/// about longest ago first (of those never asked about, the longest unchanged),
/// and none after the one whose place is taken.
#[tokio::test]
async fn a_pass_asks_github_about_eight_runners_at_most_and_stops_at_an_idle_one() -> Result<()> {
    let full = Full::new(9).await?;
    for runner in &full.runners {
        shows(full.github(), runner, "online", true);
    }
    let paths = full
        .runners
        .iter()
        .map(|runner| runner.path.clone())
        .collect::<Vec<_>>();
    let asked = || std::mem::take(&mut *locked(&full.github().runners_asked));
    full.let_work_wait().await?;
    asked();
    full.fleet.pass().await?;
    assert_eq!(asked(), paths[..8], "all busy");

    shows(full.github(), &full.runners[0], "online", false);
    seconds_pass(61).await;
    full.fleet.pass().await?;
    assert_eq!(
        asked(),
        [&paths[8..], &paths[..7]].concat(),
        "the one not asked about yet, then the others; the first not yet idle for long"
    );
    wait(full.database(), 3).await?;
    assert_eq!(full.after_a_pass().await?, [1, 2, 3, 4, 5, 6, 7, 8]);
    assert_eq!(
        asked(),
        [&paths[7..], &paths[..1]].concat(),
        "asked about longest ago first, up to the idle one"
    );
    full.finish().await
}

/// Warm runners that no waiting job wants the place of stay, and are asked about
/// again and again. They do not use up every pass's questions: a dead runner
/// behind more of them than a pass may ask about is found too.
#[tokio::test]
async fn a_dead_runner_is_found_behind_more_warm_ones_than_a_pass_asks_about() -> Result<()> {
    let full = Full::new(9).await?;
    for runner in &full.runners {
        shows(full.github(), runner, "online", false);
    }
    shows(full.github(), &full.runners[8], "offline", false);
    // A request of the pool's own waits, and no job does.
    want(full.database(), 10).await?;
    full.fleet.pass().await?;
    let mut left = Vec::new();
    for _ in 0..6 {
        wait(full.database(), 3).await?;
        left = full.after_a_pass().await?;
    }
    assert_eq!(left, [0, 1, 2, 3, 4, 5, 6, 7]);
    full.finish().await
}

// ---------------------------------------------------------------------------
// When it has a job, or could take one
// ---------------------------------------------------------------------------

/// The issue's runner B: it accepted a job, and its `acquirejob` request hangs.
/// GitHub shows the runner online and not busy, and the job still queued. The
/// runner is an organization's, tied to no repository, so a queued job in any
/// repository of the organization keeps it for as long as it waits.
///
/// Once no such job waits it is idle, whatever else is queued: a job for
/// another system, one for its own run's runner, one of a run that is over,
/// one of another organization.
#[tokio::test]
async fn a_job_queued_anywhere_in_its_organization_keeps_a_runner_that_could_take_it() -> Result<()>
{
    let full = Full::new(1).await?;
    let database = full.database();
    sql(
        database,
        &queued_job(30, 11, r#"["self-hosted","linux-large"]"#),
    )
    .await?;
    shows(full.github(), &full.runners[0], "online", false);
    full.let_work_wait().await?;
    assert_eq!(full.after_a_pass().await?, [0], "the job waits");
    wait(database, 6).await?;
    assert_eq!(full.after_a_pass().await?, [0], "6 minutes on");

    job_completed(database, 30).await?;
    sql(
        database,
        &format!(
            "{}{}{}{} UPDATE workflow_runs SET status='completed' WHERE id=33;",
            queued_job(31, 10, r#"["self-hosted","macos"]"#),
            // The pool runs it, but only by a runner of its own run (#409).
            queued_job(32, 11, r#"["linux-large--run-32"]"#),
            queued_job(33, 11, r#"["linux-large"]"#),
            queued_job(34, 20, r#"["linux-large"]"#),
        ),
    )
    .await?;
    // Seen listening at the latest now, and idle for the grace period after.
    full.fleet.pass().await?;
    wait(database, 3).await?;
    assert_eq!(
        full.after_a_pass().await?,
        Vec::<usize>::new(),
        "none of these jobs is one it could take"
    );
    full.finish().await
}

/// The issue's runner F: it accepted a job seconds before the pass. Either
/// `GridOps` has not heard of the job and GitHub shows the runner busy, or the
/// job's row names the runner while GitHub and the runner's own row still show
/// it idle. It is kept, also after the whole grace period, and without a removal
/// being tried: GitHub does not refuse every one.
#[tokio::test]
async fn a_runner_that_accepted_a_job_is_kept_before_its_row_says_so() -> Result<()> {
    for heard_of_it in [false, true] {
        let full = Full::new(1).await?;
        let taken = &full.runners[0];
        full.let_work_wait().await?;
        shows(full.github(), taken, "online", !heard_of_it);
        if heard_of_it {
            sql(full.database(), &queued_job(30, 11, r#"["linux-large"]"#)).await?;
            job_started_on(full.database(), 30, &taken.name).await?;
        }
        for minutes in [0, 1, 2] {
            wait(full.database(), minutes).await?;
            let what = format!("GridOps has heard of the job: {heard_of_it}; {minutes} minutes on");
            assert_eq!(full.after_a_pass().await?, [0], "{what}");
            assert_eq!(full.removals(), Vec::<String>::new(), "{what}");
        }
        full.finish().await?;
    }
    Ok(())
}

/// A job reaches `GridOps` while a pass waits for GitHub's answer about an idle
/// runner, which by then has listened long enough: the runner is kept, whether
/// the job names it or only waits for one like it.
#[tokio::test]
async fn a_job_that_arrives_while_github_is_asked_keeps_the_runner() -> Result<()> {
    for names_it in [false, true] {
        let full = Full::new(1).await?;
        let idle = &full.runners[0];
        let database = full.database();
        shows(full.github(), idle, "online", false);
        full.let_work_wait().await?;
        assert_eq!(full.after_a_pass().await?, [0], "first seen listening");
        wait(database, 3).await?;

        // The answer is held until the job is stored.
        let held = Arc::new(tokio::sync::Barrier::new(2));
        *locked(&full.github().lookups_meet) = Some(Arc::clone(&held));
        let asked_before = locked(&full.github().runners_asked).len();
        let arrival = async {
            while locked(&full.github().runners_asked).len() == asked_before {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            sql(database, &queued_job(30, 11, r#"["linux-large"]"#)).await?;
            if names_it {
                job_started_on(database, 30, &idle.name).await?;
            }
            held.wait().await;
            anyhow::Ok(())
        };
        let (left, arrived) = tokio::time::timeout(PASS_LIMIT, async {
            tokio::join!(full.after_a_pass(), arrival)
        })
        .await?;
        arrived?;
        let what = format!("the job names it: {names_it}");
        assert_eq!(left?, [0], "{what}");
        assert_eq!(full.removals(), Vec::<String>::new(), "{what}");
        full.finish().await?;
    }
    Ok(())
}

/// Two passes of one reconciler at once, or of two processes during a deploy,
/// both asking GitHub about the same runner before either acts: the idle runner
/// is removed once, the one with a job and the one still connecting are not, and
/// neither pass spoils what the other noted about how long a runner has
/// listened.
#[tokio::test]
async fn two_passes_at_once_take_one_idle_runner_once() -> Result<()> {
    for other_process in [false, true] {
        Box::pin(two_passes(other_process))
            .await
            .with_context(|| format!("two processes: {other_process}"))?;
    }
    Ok(())
}

async fn two_passes(other_process: bool) -> Result<()> {
    let full = Full::new(3).await?;
    let database = full.database();
    let [working, connecting, idle] = [0, 1, 2].map(|index| &full.runners[index]);
    sql(database, &queued_job(30, 11, r#"["linux-large"]"#)).await?;
    job_started_on(database, 30, &working.name).await?;
    shows(full.github(), working, "online", false);
    shows(full.github(), connecting, "offline", false);
    shows(full.github(), idle, "online", false);
    full.let_work_wait().await?;

    let first = &full.fleet.setup.app;
    // One process shares what it keeps in memory; another has its own.
    let second = if other_process {
        full.fleet.setup.second_reconciler().await?
    } else {
        first.clone()
    };
    *locked(&full.github().lookups_meet) = Some(Arc::new(tokio::sync::Barrier::new(2)));
    let both = async || {
        tokio::time::timeout(PASS_LIMIT * 2, async {
            tokio::join!(run_pass(first), run_pass(&second))
        })
        .await
    };
    both().await?;
    assert_eq!(full.in_service().await?, [0, 1, 2], "first seen");
    wait(database, 1).await?;
    both().await?;
    assert_eq!(full.in_service().await?, [0, 1, 2], "a minute on");
    wait(database, 2).await?;
    both().await?;
    assert_eq!(full.in_service().await?, [0, 1], "three minutes on");
    assert_eq!(full.removals(), [idle.path.as_str()], "removed once");
    let recorded: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM audit_events WHERE action='runner.deleted' AND target_id=?",
    )
    .bind(&idle.id)
    .fetch_one(database)
    .await?;
    assert_eq!(recorded, 1, "recorded once");
    if other_process {
        second.database.close().await;
    }
    full.finish().await
}

// ---------------------------------------------------------------------------
// The other rules that remove idle runners, on the built-in host
// ---------------------------------------------------------------------------

/// `Setup` with only the pool `ci` wanting runners: `scope`, Docker,
/// `desired` runners.
async fn built_in(scope: &str, repository: &str, desired: i64) -> Result<Setup> {
    Setup::new(
        &format!(
            r#"{REPOSITORIES} UPDATE runner_pools SET desired_count=0;
               INSERT INTO runner_pools (id,installation_id,repository_id,name,scope,image,provider,providers,labels,docker_image,tart_image,desired_count,min_count,max_count,autoscaling_enabled,created_at,updated_at)
                 VALUES ('ci',1,{repository},'ci','{scope}','runner:latest','docker','["docker"]','["ci"]','runner:latest','',{desired},{desired},{desired},1,9,9);"#
        ),
        tart_lane::SLOT_WATCH_INTERVAL,
    )
    .await
}

async fn pass(setup: &Setup) -> Result<()> {
    tokio::time::timeout(PASS_LIMIT, run_pass(&setup.app)).await?;
    Ok(())
}

/// The pool's runners in service, oldest first.
async fn ci_runners(setup: &Setup) -> Result<Vec<Listed>> {
    let database = &setup.app.database;
    let ids: Vec<String> = sqlx::query_scalar(
        "SELECT id FROM runners WHERE pool_id='ci' AND deleted_at IS NULL ORDER BY created_at,rowid",
    )
    .fetch_all(database)
    .await?;
    let mut listed = Vec::new();
    for id in ids {
        listed.push(runner(database, &id).await?);
    }
    Ok(listed)
}

/// Moving a runner to a repository with work takes only an idle one: not one
/// that has only just started, nor one an open job names though its row is not
/// marked busy.
#[tokio::test]
async fn rebalancing_takes_no_runner_that_connects_or_has_a_job() -> Result<()> {
    let setup = built_in("repository", "10", 1).await?;
    let database = &setup.app.database;
    sql(
        database,
        &format!(
            "INSERT INTO runner_pool_repositories (pool_id,repository_id,created_at) VALUES ('ci',10,1),('ci',11,2);
             {}",
            queued_job(30, 11, r#"["ci"]"#)
        ),
    )
    .await?;
    pass(&setup).await?;
    let started = ci_runners(&setup).await?;
    assert_eq!(started.len(), 1, "{started:?}");
    let first = &started[0];
    assert!(first.path.starts_with("/repos/octo-org/web/"), "{first:?}");

    // Its job is gone before it took it, and repository 10 has one.
    job_completed(database, 30).await?;
    sql(database, &queued_job(31, 10, r#"["ci"]"#)).await?;
    pass(&setup).await?;
    assert!(
        runner(database, &first.id).await?.in_service,
        "removed while it connects"
    );

    sql(database, &queued_job(32, 11, r#"["ci"]"#)).await?;
    job_started_on(database, 32, &first.name).await?;
    wait(database, 5).await?;
    pass(&setup).await?;
    assert!(
        runner(database, &first.id).await?.in_service,
        "removed with a job"
    );

    job_completed(database, 32).await?;
    pass(&setup).await?;
    assert!(
        !runner(database, &first.id).await?.in_service,
        "an idle runner no longer moves to the repository with work"
    );
    setup.finish().await
}

/// A runner deleted after a pass has read it, and before the pass writes what
/// the manager says of its container, stays deleted (#412).
#[tokio::test]
async fn a_pass_does_not_put_a_deleted_runner_back_in_service() -> Result<()> {
    let setup = built_in("organization", "NULL", 2).await?;
    let database = &setup.app.database;
    pass(&setup).await?;
    let started = ci_runners(&setup).await?;
    assert_eq!(started.len(), 2, "{started:?}");
    let (older, newer) = (&started[0].id, &started[1].id);
    // The newest is the first to be written, and the other one goes then.
    sql(
        database,
        &format!(
            "UPDATE runners SET created_at=created_at+1 WHERE id='{newer}';
             CREATE TRIGGER meanwhile AFTER UPDATE OF last_heartbeat_at ON runners WHEN NEW.id='{newer}'
               BEGIN UPDATE runners SET status='deleted',deleted_at=1 WHERE id='{older}'; END;"
        ),
    )
    .await?;
    pass(&setup).await?;
    let status: String = sqlx::query_scalar("SELECT status FROM runners WHERE id=?")
        .bind(older)
        .fetch_one(database)
        .await?;
    assert_eq!(status, "deleted");
    setup.finish().await
}

/// An operator lowers a pool's size: an idle runner goes at once, however new
/// it is, and not the one an open job names though its row is not marked busy.
#[tokio::test]
async fn a_smaller_pool_loses_an_idle_runner_at_once_and_none_with_a_job() -> Result<()> {
    let setup = built_in("organization", "NULL", 2).await?;
    let database = &setup.app.database;
    pass(&setup).await?;
    let started = ci_runners(&setup).await?;
    assert_eq!(started.len(), 2, "{started:?}");
    let (idle, working) = (&started[0], &started[1]);
    // The newest is the first to be looked at.
    sqlx::query("UPDATE runners SET created_at=created_at+1 WHERE id=?")
        .bind(&working.id)
        .execute(database)
        .await?;
    sql(database, &queued_job(30, 11, r#"["ci"]"#)).await?;
    job_started_on(database, 30, &working.name).await?;

    sql(
        database,
        "UPDATE runner_pools SET min_count=1,desired_count=1 WHERE id='ci'",
    )
    .await?;
    pass(&setup).await?;
    let left = ci_runners(&setup)
        .await?
        .into_iter()
        .map(|runner| runner.id)
        .collect::<Vec<_>>();
    assert_eq!(left, [working.id.as_str()], "{idle:?} is the idle one");
    setup.finish().await
}

// ---------------------------------------------------------------------------
// What it reads
// ---------------------------------------------------------------------------

/// The pick and the claim search `runners` and `workflow_jobs` through an index,
/// and read no finished job: production's database is large.
#[tokio::test]
async fn the_pick_and_the_claim_read_runners_and_jobs_through_indexes() -> Result<()> {
    const OPEN: &str = "workflow_jobs_open_created_idx";
    const RUNNERS: [&str; 2] = ["r", "taken"];
    const JOBS: [&str; 2] = ["wj", "run"];
    let directory = tempfile::Builder::new()
        .prefix("gridops-eviction-plan-")
        .tempdir()?;
    let database = gridops_core::connect_database_path(&directory.path().join("db.sqlite")).await?;
    let mut wrong = Vec::new();
    for (name, statement, runner_index, reads) in [
        (
            "IDLE_FLEET_RUNNERS",
            IDLE_FLEET_RUNNERS,
            "runners_pool_status_idx",
            RUNNERS.to_vec(),
        ),
        (
            "CLAIM_IDLE_FLEET_RUNNER",
            CLAIM_IDLE_FLEET_RUNNER,
            "sqlite_autoindex_runners_1",
            [RUNNERS, JOBS].concat(),
        ),
        (
            "IDLE_PLAIN_RUNNERS",
            gridops_core::idle_runner::IDLE_PLAIN_RUNNERS,
            "runners_pool_status_idx",
            RUNNERS.to_vec(),
        ),
        (
            "WAITING_PLAIN_JOBS",
            gridops_core::idle_runner::WAITING_PLAIN_JOBS,
            "none of them",
            JOBS.to_vec(),
        ),
    ] {
        let plan: Vec<String> = sqlx::query(sqlx::AssertSqlSafe(format!(
            "EXPLAIN QUERY PLAN {statement}"
        )))
        .fetch_all(&database)
        .await?
        .iter()
        .map(|row| row.get("detail"))
        .collect();
        // Each table read, and every index it may be read through; all of them
        // are used.
        for (table, indexes) in [
            ("r", &[runner_index][..]),
            // Only plain runners are candidates: every open job is read, through
            // the partial index of the open jobs.
            ("taken", &[OPEN]),
            ("wj", &[OPEN]),
            ("run", &["INTEGER PRIMARY KEY"]),
        ] {
            let steps = plan
                .iter()
                .filter(|step| {
                    step.starts_with(&format!("SEARCH {table} "))
                        || step.starts_with(&format!("SCAN {table} "))
                        || **step == format!("SCAN {table}")
                })
                .collect::<Vec<_>>();
            // Walking the partial index of the open jobs reads no finished one.
            let bounded = steps.iter().all(|step| {
                (step.starts_with("SEARCH ") || step.contains(OPEN))
                    && indexes.iter().any(|index| step.contains(index))
            });
            let used = !reads.contains(&table)
                || indexes
                    .iter()
                    .all(|index| steps.iter().any(|step| step.contains(index)));
            if !(bounded && used) {
                wrong.push(format!("{name}, {table}: {plan:#?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    database.close().await;
    directory.close()?;
    Ok(())
}

// ---------------------------------------------------------------------------
// What counts as a job it could take, and how long GitHub may take to answer
// ---------------------------------------------------------------------------

/// Only a job that is `queued`, in a repository the runner serves, and that
/// the runner's pool runs by its labels keeps an idle runner. One held for a
/// deployment approval (`waiting`) or asking only for a GitHub-hosted label may
/// wait for ever, and would keep every idle runner of an organization for as
/// long, while the work that waits for a place gets none.
#[tokio::test]
async fn only_a_queued_job_the_pool_runs_keeps_an_idle_runner() -> Result<()> {
    for (what, labels, status, kept) in [
        (
            "a job held for an approval",
            r#"["self-hosted","linux-large"]"#,
            "waiting",
            false,
        ),
        (
            "a job for a GitHub-hosted label",
            r#"["ubuntu-latest"]"#,
            "queued",
            false,
        ),
        (
            "a job for a GitHub-hosted label and one the pool has",
            r#"["ubuntu-latest","linux-large"]"#,
            "queued",
            false,
        ),
        (
            "a job for a system the pool does not run",
            r#"["self-hosted","macos"]"#,
            "queued",
            false,
        ),
        (
            "a queued job the pool runs",
            r#"["self-hosted","linux-large"]"#,
            "queued",
            true,
        ),
        (
            "a queued job asking for the system labels only",
            r#"["self-hosted","linux"]"#,
            "queued",
            true,
        ),
    ] {
        let full = Full::new(1).await?;
        let database = full.database();
        sql(
            database,
            &format!(
                "{} UPDATE workflow_jobs SET status='{status}' WHERE id=40;",
                queued_job(40, 11, labels)
            ),
        )
        .await?;
        shows(full.github(), &full.runners[0], "online", false);
        full.let_work_wait().await?;
        assert_eq!(
            full.after_a_pass().await?,
            [0],
            "first seen listening; {what}"
        );
        wait(database, 3).await?;
        let left = full.after_a_pass().await?;
        assert_eq!(
            left,
            if kept { vec![0] } else { Vec::new() },
            "idle for the grace period; {what}"
        );
        full.finish().await?;
    }
    Ok(())
}

/// A pool with an x64 and an arm64 platform: a queued job that asks for arm64
/// is one the arm64 runners could take, not the x64 runner, which gives up its
/// place; one that asks for x64 keeps it.
#[tokio::test]
async fn a_job_for_another_architecture_of_its_pool_does_not_keep_an_idle_runner() -> Result<()> {
    for (what, label, kept) in [("arm64", "arm64", false), ("x64", "x64", true)] {
        let full = Full::new(1).await?;
        let database = full.database();
        let target: String = sqlx::query_scalar("SELECT target_id FROM profile_ci_targets LIMIT 1")
            .fetch_one(database)
            .await?;
        sql(
            database,
            &format!(
                "INSERT INTO pool_execution_profiles (id,pool_id,name,revision,enabled,runtime_kind,execution_os,architecture,mode,
                     requires_docker_socket,all_authorized_hosts,image,labels_json,cpu_millis,memory_mib,disk_bytes,placement,created_at,updated_at)
                   SELECT 'c1000000-0000-4000-8000-000000000003',pool_id,'linux-arm64-docker',revision,enabled,runtime_kind,execution_os,'arm64',mode,
                     requires_docker_socket,all_authorized_hosts,image,labels_json,cpu_millis,memory_mib,disk_bytes,placement,3,3
                     FROM pool_execution_profiles WHERE pool_id='pool-gh' AND architecture='x64';
                 INSERT INTO profile_ci_targets (profile_id,target_id,enabled)
                   VALUES ('c1000000-0000-4000-8000-000000000003','{target}',1);
                 {}",
                queued_job(40, 11, &format!(r#"["self-hosted","linux-large","{label}"]"#))
            ),
        )
        .await?;
        shows(full.github(), &full.runners[0], "online", false);
        full.let_work_wait().await?;
        assert_eq!(full.after_a_pass().await?, [0], "first seen; {what}");
        wait(database, 3).await?;
        assert_eq!(
            full.after_a_pass().await?,
            if kept { vec![0] } else { Vec::new() },
            "idle for the grace period; a job for {what}"
        );
        full.finish().await?;
    }
    Ok(())
}

/// The runner's own platform was switched off or archived, so only the built-in
/// host's still says which labels the pool runs. A queued job that asks for that
/// host's architecture by name keeps the runner: in the pick, and in the claim
/// when the job comes while GitHub is asked. Both statements need the
/// architecture's name for this, so it fails when a value lands in another's
/// place, as when numbered and anonymous binds are mixed.
#[tokio::test]
async fn the_pick_and_the_claim_know_the_built_in_hosts_architecture() -> Result<()> {
    let architecture = gridops_core::runner_arch_label().to_lowercase();
    let job = queued_job(
        40,
        11,
        &format!(r#"["self-hosted","linux","{architecture}"]"#),
    );
    let mut wrong = Vec::new();
    for off in ["enabled=0", "archived_at=1"] {
        let platform_off = format!(
            "UPDATE pool_execution_profiles SET architecture='{architecture}',{off} WHERE pool_id='pool-gh';"
        );

        let full = Full::new(1).await?;
        let database = full.database();
        full.let_work_wait().await?;
        let picked = || idle_fleet_runner_to_evict(database, "pool-gh", now_millis());
        sql(database, &platform_off).await?;
        assert_eq!(
            picked().await?.as_ref(),
            Some(&full.runners[0].id),
            "the setup: without the job the runner is picked"
        );
        sql(database, &job).await?;
        if picked().await?.is_some() {
            wrong.push(format!("{off}: the pick takes the runner"));
        }
        full.finish().await?;

        let full = Full::new(1).await?;
        let database = full.database();
        shows(full.github(), &full.runners[0], "online", false);
        full.let_work_wait().await?;
        assert_eq!(full.after_a_pass().await?, [0], "first seen listening");
        wait(database, 3).await?;
        let held = Arc::new(tokio::sync::Barrier::new(2));
        *locked(&full.github().lookups_meet) = Some(Arc::clone(&held));
        let asked_before = locked(&full.github().runners_asked).len();
        let arrival = async {
            while locked(&full.github().runners_asked).len() == asked_before {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            sql(database, &format!("{platform_off}{job}")).await?;
            held.wait().await;
            anyhow::Ok(())
        };
        let (left, arrived) = tokio::time::timeout(PASS_LIMIT, async {
            tokio::join!(full.after_a_pass(), arrival)
        })
        .await?;
        arrived?;
        if left? != [0] {
            wrong.push(format!("{off}: the claim takes the runner"));
        }
        full.finish().await?;
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    Ok(())
}

/// GitHub does not answer: the pass stops waiting after ten seconds and takes
/// no runner of the pool, however many it had still to ask about. Once GitHub
/// answers again the idle runner is found.
#[tokio::test]
async fn a_github_that_does_not_answer_holds_a_pass_for_ten_seconds_at_most() -> Result<()> {
    let full = Full::new(2).await?;
    let database = full.database();
    for runner in &full.runners {
        shows(full.github(), runner, "online", false);
    }
    full.let_work_wait().await?;
    assert_eq!(full.after_a_pass().await?, [0, 1], "first seen listening");
    wait(database, 3).await?;

    *locked(&full.github().lookups_hang) = true;
    let asked = || locked(&full.github().runners_asked).len();
    let asked_before = asked();
    let stuck = async {
        full.fleet.fresh().await?;
        let elapsed = tokio::time::Instant::now();
        run_pass(&full.fleet.setup.app).await;
        anyhow::Ok(elapsed.elapsed())
    };
    let clock = async {
        while asked() == asked_before {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(9)).await;
        // Not yet: the limit is ten seconds from the first question.
        assert_eq!(asked(), asked_before + 1);
        tokio::time::advance(Duration::from_secs(2)).await;
        tokio::time::resume();
    };
    let (elapsed, ()) = tokio::time::timeout(Duration::from_secs(60), async {
        tokio::join!(stuck, clock)
    })
    .await?;
    let elapsed = elapsed?;
    assert!(
        elapsed >= Duration::from_secs(10) && elapsed < Duration::from_secs(12),
        "the pass waited {elapsed:?}"
    );
    assert_eq!(
        asked(),
        asked_before + 1,
        "it asked about one runner and gave up on the rest"
    );
    assert_eq!(full.in_service().await?, [0, 1]);
    assert_eq!(full.removals(), Vec::<String>::new());

    *locked(&full.github().lookups_hang) = false;
    seconds_pass(61).await;
    assert_eq!(
        full.after_a_pass().await?,
        [0],
        "GitHub answers again, about the runner it was not asked about just now first"
    );
    full.finish().await
}

// ---------------------------------------------------------------------------
// What it costs
// ---------------------------------------------------------------------------

/// Lets `seconds` pass on `tokio`'s clock only.
async fn seconds_pass(seconds: u64) {
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(seconds)).await;
    tokio::time::resume();
}

/// GitHub is asked about the same runner at most once a minute, however close
/// the passes are, and also when it does not answer.
#[tokio::test]
async fn a_runner_is_not_asked_about_again_within_a_minute() -> Result<()> {
    let full = Full::new(2).await?;
    // The first answers busy; GitHub knows nothing of the second (404).
    shows(full.github(), &full.runners[0], "online", true);
    full.let_work_wait().await?;
    locked(&full.github().runners_asked).clear();
    for _ in 0..5 {
        full.fleet.pass().await?;
    }
    assert_eq!(
        locked(&full.github().runners_asked).len(),
        2,
        "five passes, one question about each, answered or not"
    );
    seconds_pass(61).await;
    full.fleet.pass().await?;
    assert_eq!(
        locked(&full.github().runners_asked).len(),
        4,
        "a minute later"
    );
    full.finish().await
}

/// A pass reads the demand of each pool once, however many idle runners there
/// are: a job waiting behind another pool's start request is looked for in that
/// pool's demand, which takes tens of milliseconds on a large database (#405).
#[tokio::test]
async fn a_pass_reads_each_pools_demand_once_however_many_runners_are_idle() -> Result<()> {
    let mut reads = Vec::new();
    for runners in [2, 6] {
        let full = Full::new(runners).await?;
        for runner in &full.runners {
            shows(full.github(), runner, "online", false);
        }
        full.let_work_wait().await?;
        // The other pool's job is done, its start request still waits: no runner
        // goes, so each of them is looked at in one pass.
        sql(
            full.database(),
            "UPDATE workflow_jobs SET status='completed' WHERE id=9000",
        )
        .await?;
        full.fleet.pass().await?;
        let app = &full.fleet.setup.app;
        let before = ["pool-gh", "pool-two"].map(|pool| app.demands.reads_of(pool));
        wait(full.database(), 3).await?;
        locked(&full.github().runners_asked).clear();
        assert_eq!(full.after_a_pass().await?.len(), runners, "none goes");
        assert_eq!(
            locked(&full.github().runners_asked).len(),
            runners,
            "every runner had listened for the grace period and was looked at"
        );
        reads.push(
            ["pool-gh", "pool-two"]
                .into_iter()
                .zip(before)
                .map(|(pool, before)| app.demands.reads_of(pool) - before)
                .collect::<Vec<_>>(),
        );
        full.finish().await?;
    }
    // Each pool's own pass reads its demand, and pool-two's is also read for the
    // eviction in pool-gh, once, whatever the number of idle runners.
    assert_eq!(reads, [[1, 2], [1, 2]], "reads of pool-gh and pool-two");
    Ok(())
}

/// A pass that finds no idle runner reads no demand besides the pools' own.
#[tokio::test]
async fn a_pass_with_no_idle_runner_reads_no_other_demand() -> Result<()> {
    let full = Full::new(2).await?;
    full.let_work_wait().await?;
    let app = &full.fleet.setup.app;
    let before = app.demands.reads_of("pool-two");
    // The runners connected a moment ago: none may be taken.
    for runner in &full.runners {
        full.online_for(runner, 0).await?;
    }
    full.after_a_pass().await?;
    assert_eq!(
        app.demands.reads_of("pool-two") - before,
        1,
        "its own, once"
    );
    assert_eq!(locked(&full.github().runners_asked).len(), 0);
    full.finish().await
}

/// Only the start requests that a machine could take count for the runners on
/// it: a request for another machine's platform gives no runner here a reason
/// to go.
#[tokio::test]
async fn only_the_requests_a_runners_machine_could_take_count() -> Result<()> {
    let full = Full::new(1).await?;
    full.let_work_wait().await?;
    let database = full.database();
    let machine = gridops_core::fleet::warm_runner::machine_of(database, &full.runners[0].id)
        .await?
        .context("the runner is placed on a machine")?;
    let here = gridops_core::fleet::warm_runner::queued_requests_on(database, &machine).await?;
    let pools: std::collections::BTreeSet<_> = here.iter().map(|r| r.pool_id.as_str()).collect();
    assert_eq!(pools, ["pool-gh", "pool-two"].into(), "{here:?}");
    let elsewhere = gridops_core::fleet::warm_runner::queued_requests_on(
        database,
        "b1000000-0000-4000-8000-0000000000ff",
    )
    .await?;
    assert_eq!(elsewhere, [], "a machine none of them could run on");

    // The platforms also serve another target, the only one the machine is granted now.
    let other = targets::ensure_target(
        database,
        &CiTarget::GithubRepository {
            installation_id: ExternalId::new(1)?,
            repository_id: ExternalId::new(10)?,
        },
    )
    .await?;
    sql(
        database,
        &format!(
            "INSERT INTO profile_ci_targets (profile_id,target_id,enabled) SELECT id,'{other}',1 FROM pool_execution_profiles;
             INSERT INTO host_target_grants (host_id,target_id,allow_schedule,allow_docker_socket,revision) VALUES ('{machine}','{other}',1,1,1);
             UPDATE host_target_grants SET revoked_at=1 WHERE target_id!='{other}';"
        ),
    )
    .await?;
    assert_eq!(
        warm_runner::queued_requests_on(database, &machine).await?,
        [],
        "a machine that may not serve their target"
    );
    sql(database, "UPDATE host_target_grants SET revoked_at=NULL").await?;
    assert_eq!(
        warm_runner::queued_requests_on(database, &machine).await?,
        here,
        "the setup: only the grant was missing"
    );

    for failure in 0..3 {
        sql(
            database,
            &format!(
                "INSERT INTO fleet_events (id,host_id,kind,detail_json,created_at)
                   VALUES ('failure-{failure}','{machine}','placement_failed','{{\"reason\":\"start_deadline_expired\"}}',{})",
                now_millis()
            ),
        )
        .await?;
    }
    assert_eq!(
        warm_runner::queued_requests_on(database, &machine).await?,
        [],
        "a machine whose starts keep failing"
    );
    full.finish().await
}

/// What a pool plans its own pass from is read at the start of that pass, not
/// taken from what another pool's eviction read before it.
#[tokio::test]
async fn a_pool_plans_from_a_demand_read_in_its_own_pass() -> Result<()> {
    let full = Full::new(1).await?;
    full.let_work_wait().await?;
    let app = &full.fleet.setup.app;
    app.demands.begin_pass().await;
    let reads_before = app.demands.reads_of("pool-two");
    let shown = app.sightings.last_shown();
    let early = app.demands.of(&app.database, "pool-two", 1, &shown).await?;
    assert!(
        early.queued_starts.iter().any(|start| start.for_a_job),
        "a job waits behind a request of pool-two: {early:?}"
    );
    sql(
        full.database(),
        "UPDATE workflow_jobs SET status='completed' WHERE id=9000",
    )
    .await?;
    let cached = app.demands.of(&app.database, "pool-two", 1, &shown).await?;
    assert_eq!(cached, early, "another pool's eviction takes what was read");
    let own = app
        .demands
        .fresh(&app.database, "pool-two", 1, &shown)
        .await?;
    assert!(
        own.queued_starts.iter().all(|start| !start.for_a_job),
        "the pool's own pass sees the job gone: {own:?}"
    );
    assert_eq!(
        app.demands.reads_of("pool-two") - reads_before,
        2,
        "one cached, one fresh"
    );
    full.finish().await
}

/// What the eviction adds to a pass on a database of production's size: 140,000
/// jobs, 150 of them waiting, 12 idle runners. Not part of the suite; run with
/// `cargo test -p gridops-reconciler --locked [--release] -- --ignored
/// --nocapture the_eviction_adds`.
#[tokio::test]
#[ignore = "a measurement, not a test"]
async fn the_eviction_adds_little_to_a_pass_on_a_large_database() -> Result<()> {
    let full = Full::new(12).await?;
    let database = full.database();
    let old = now_millis() - 3 * 24 * 60 * MINUTE;
    sql(
        database,
        &format!(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<35000)
             INSERT INTO workflow_runs (id,repository_id,workflow_name,run_number,event,status,conclusion,head_sha,html_url,github_created_at,github_updated_at,created_at,updated_at)
               SELECT 100000+i,10+(i%2),'CI',i,'push','completed','success','abc','https://github.com/octo-org/app/actions/runs/'||i,{old},{old},{old},{old} FROM n;
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<140000)
             INSERT INTO workflow_jobs (id,run_id,name,status,conclusion,labels,html_url,created_at,started_at,completed_at,updated_at)
               SELECT 1000000+i,100000+1+(i%35000),'job-'||i,'completed','success','[\"self-hosted\",\"linux-large\"]','https://github.com/octo-org/app/actions/runs/1/job/'||i,{old},{old},{old},{old} FROM n;"
        ),
    )
    .await?;
    let queued = now_millis() - MINUTE;
    sql(
        database,
        &format!(
            "INSERT INTO workflow_runs (id,repository_id,workflow_name,run_number,event,status,head_branch,head_sha,html_url,github_created_at,github_updated_at,created_at,updated_at)
               VALUES (900,10,'CI',1,'pull_request','in_progress','topic','abc','https://github.com/octo-org/app/actions/runs/900',{queued},{queued},{queued},{queued});
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<150)
             INSERT INTO workflow_jobs (id,run_id,name,status,labels,html_url,created_at,updated_at)
               SELECT 9000+i,900,'job-'||i,'queued','[\"other-label\"]','https://github.com/octo-org/app/actions/runs/900/job/'||i,{queued},{queued} FROM n;"
        ),
    )
    .await?;
    add_a_pool(database).await?;
    sql(database, "ANALYZE").await?;
    for runner in &full.runners {
        shows(full.github(), runner, "online", false);
    }
    want(database, full.runners.len() + 2).await?;
    full.fleet.pass().await?;
    full.age().await?;
    wait(database, 3).await?;

    let app = &full.fleet.setup.app;
    let timed = async |what: &str| -> Result<()> {
        app.demands.begin_pass().await;
        let started = std::time::Instant::now();
        let shown = app.sightings.last_shown();
        let (candidates, _) = {
            let mut connection = app.database.acquire().await?;
            idle_fleet_runners(&mut connection, "pool-gh", now_millis(), &shown, false).await?
        };
        let found = started.elapsed();
        let mut requests = std::collections::HashMap::new();
        let mut wanted = 0;
        for (id, _) in &candidates {
            wanted += i32::from(
                wanted_place(app, "pool-gh", id, false, &mut requests)
                    .await?
                    .is_some(),
            );
        }
        eprintln!(
            "MEASURE {what}: {} candidates in {found:?}; {wanted} wanted; all in {:?}; pool-two demand read {} time(s)",
            candidates.len(),
            started.elapsed(),
            app.demands.reads_of("pool-two"),
        );
        Ok(())
    };
    timed("12 idle runners, 3 pools, 140,000 jobs").await?;
    timed("again, a new pass").await?;
    // Three were given up a moment ago.
    for runner in &full.runners[..3] {
        let machine = warm_runner::machine_of(&app.database, &runner.id).await?;
        let count = app.sightings.given_up.snapshot().count();
        assert!(app.sightings.given_up.note(
            &runner.id,
            "pool-gh",
            &machine.unwrap_or_default(),
            count
        ));
    }
    timed("three given up").await?;
    for runner in &full.runners[..3] {
        app.sightings.given_up.forget(&runner.id);
    }
    // No candidate: the runners connected a moment ago.
    for runner in &full.runners {
        full.online_for(runner, 0).await?;
    }
    timed("no idle runner").await?;
    let started = std::time::Instant::now();
    gridops_core::pool_demand(
        &app.database,
        "pool-two",
        2,
        now_millis() - FLEET_IDLE_EVICTION_GRACE_MS,
        &app.sightings.last_shown(),
    )
    .await?;
    eprintln!("MEASURE one pool_demand call: {:?}", started.elapsed());
    full.finish().await
}

// ---------------------------------------------------------------------------
// Start requests whose runner is gone (#295)
// ---------------------------------------------------------------------------

/// The pool's start requests that wait for a machine, each with its runner, the
/// oldest first.
async fn waiting_requests(database: &SqlitePool) -> Result<Vec<(String, String)>> {
    Ok(sqlx::query_as(
        "SELECT id,workload_id FROM workload_intents
          WHERE pool_id='pool-gh' AND status='queued' ORDER BY created_at,rowid",
    )
    .fetch_all(database)
    .await?)
}

/// A start request with its operation, and its runner's row.
#[derive(Debug, PartialEq, Eq, FromRow)]
struct Asked {
    request: String,
    operation: String,
    runner: String,
    failure: Option<String>,
}

fn asked(request: &str, runner: &str, failure: Option<&str>) -> Asked {
    Asked {
        request: request.to_owned(),
        operation: request.to_owned(),
        runner: runner.to_owned(),
        failure: failure.map(str::to_owned),
    }
}

async fn request(database: &SqlitePool, id: &str) -> Result<Asked> {
    sqlx::query_as(
        "SELECT i.status AS request,o.status AS operation,r.status AS runner,r.failure_reason AS failure
           FROM workload_intents i JOIN fleet_operations o ON o.id=i.id
           JOIN runners r ON r.id=i.workload_id WHERE i.id=?",
    )
    .bind(id)
    .fetch_one(database)
    .await
    .context("the start request")
}

impl Full {
    /// One more runner is wanted than the machine has room for: its request and
    /// its row. As [`Full::let_work_wait`], the pass that makes it takes none.
    async fn let_one_wait(&self) -> Result<(String, String)> {
        for runner in &self.runners {
            self.online_for(runner, 0).await?;
        }
        want(self.database(), self.runners.len() + 1).await?;
        self.fleet.pass().await?;
        let mut waiting = waiting_requests(self.database()).await?;
        anyhow::ensure!(waiting.len() == 1, "{waiting:?} wait, not one");
        self.age().await?;
        Ok(waiting.remove(0))
    }

    /// Whether the pool's platform counts as one a machine could start a runner
    /// of right away.
    async fn machine_ready(&self) -> Result<bool> {
        self.fleet.fresh().await?;
        let profile: String =
            sqlx::query_scalar("SELECT id FROM pool_execution_profiles WHERE pool_id='pool-gh'")
                .fetch_one(self.database())
                .await?;
        Ok(
            gridops_core::fleet::targets::machine_ready(self.database(), "pool-gh", &profile)
                .await?,
        )
    }
}

/// A runner's row goes without its start request, as before this was fixed.
async fn gone(database: &SqlitePool, runner: &str, status: &str) -> Result<()> {
    sqlx::query(
        "UPDATE runners SET status=?1,deleted_at=CASE WHEN ?1='deleted' THEN 1 END WHERE id=?2",
    )
    .bind(status)
    .bind(runner)
    .execute(database)
    .await?;
    Ok(())
}

/// The machine's one warm runner is registered with `platform`. A runner of
/// another than GitHub gives up its place for any request that waits, so a dead
/// one costs it; GitHub's goes only for a job that waits (#405).
async fn registered_with(full: &Full, platform: &str) -> Result<()> {
    shows(full.github(), &full.runners[0], "online", false);
    sqlx::query("UPDATE runners SET ci_platform=? WHERE id=?")
        .bind(platform)
        .bind(&full.runners[0].id)
        .execute(full.database())
        .await?;
    Ok(())
}

/// A request whose runner is gone is no work that waits: the pass cancels it,
/// so the pool's one warm runner is not given up for it, and its platform counts
/// as ready again. While its runner was there the request did wait.
#[tokio::test]
async fn a_request_whose_runner_is_gone_costs_no_warm_runner() -> Result<()> {
    for (platform, status) in [
        ("github", "deleted"),
        ("github", "failed"),
        ("gitlab", "deleted"),
        ("gitlab", "failed"),
    ] {
        let what = format!("{platform}, {status}");
        let full = Full::new(1).await?;
        registered_with(&full, platform).await?;
        let (dead, runner) = full.let_one_wait().await?;
        assert!(!full.machine_ready().await?, "a live request waits");
        gone(full.database(), &runner, status).await?;
        want(full.database(), 1).await?;
        assert!(!full.machine_ready().await?, "{what}: before the pass");

        assert_eq!(full.after_a_pass().await?, [0], "{what}: first seen");
        assert!(full.machine_ready().await?, "{what}: after the pass");
        assert_eq!(
            request(full.database(), &dead).await?,
            // A failed runner is deleted by the pass, as any is.
            asked("cancelled", "deleted", None),
            "{what}"
        );
        wait(full.database(), 3).await?;
        assert_eq!(
            full.after_a_pass().await?,
            [0],
            "{what}: listening for the grace period"
        );
        assert_eq!(full.removals(), Vec::<String>::new(), "{what}");
        full.finish().await?;
    }
    Ok(())
}

/// Nor in the pass that deletes the runner: that pass has looked for such
/// requests before it scales the pool down, and gives up warm runners after.
#[tokio::test]
async fn a_pass_that_deletes_a_waiting_runner_gives_up_no_warm_one_for_it() -> Result<()> {
    for platform in ["github", "gitlab"] {
        let full = Full::new(1).await?;
        registered_with(&full, platform).await?;
        let (request_id, waiting) = full.let_one_wait().await?;
        if platform == "github" {
            assert_eq!(full.after_a_pass().await?, [0], "first seen listening");
            wait(full.database(), 3).await?;
        }
        want(full.database(), 1).await?;
        for pass in ["the pass that scales down", "the next"] {
            assert_eq!(full.after_a_pass().await?, [0], "{platform}, {pass}");
            assert_eq!(
                request(full.database(), &request_id).await?,
                asked("cancelled", "deleted", None),
                "{platform}, {pass}: the runner that waited is the one deleted"
            );
        }
        assert!(!runner(full.database(), &waiting).await?.in_service);
        assert_eq!(full.removals(), Vec::<String>::new());
        full.finish().await?;
    }
    Ok(())
}

/// The issue's own test: a runner deleted while it starts takes its request with
/// it, in the same step, and the next pass places the pool's newer request.
#[tokio::test]
async fn deleting_a_starting_runner_cancels_its_request_and_the_next_one_is_placed() -> Result<()> {
    let full = Full::new(1).await?;
    let (app, database) = (&full.fleet.setup.app, full.database());
    let (older, starting) = full.let_one_wait().await?;
    let pool = load_pool(database, "pool-gh").await?.context("the pool")?;
    let view = ManagerView::from_list(
        manager_request::<ManagerRunners>(app, Method::GET, MANAGER_RUNNER_LIST, None).await?,
    );
    let starting = runners(app, "pool-gh")
        .await?
        .into_iter()
        .find(|runner| runner.id == starting)
        .context("the runner that starts")?;
    assert!(delete_runner(app, &view, &pool, &starting).await?);
    assert_eq!(
        request(database, &older).await?,
        asked("cancelled", "deleted", None)
    );

    let (newer, _) = full.let_one_wait().await?;
    sql(database, "UPDATE host_resource_domains SET cpu_millis=2000").await?;
    full.fleet.pass().await?;
    assert_eq!(request(database, &newer).await?.request, "admitted");
    assert_eq!(request(database, &older).await?.request, "cancelled");
    full.finish().await
}

/// A pool that prefers machines and may use the built-in host starts its next
/// runner on the machine that has room, whatever dead request it had there.
#[tokio::test]
async fn a_dead_request_sends_no_runner_to_the_built_in_host() -> Result<()> {
    let full = Full::new(1).await?;
    let (_, dead) = full.let_one_wait().await?;
    gone(full.database(), &dead, "deleted").await?;
    sql(
        full.database(),
        "UPDATE pool_execution_profiles SET placement='machines_first' WHERE pool_id='pool-gh';
         UPDATE host_resource_domains SET cpu_millis=2000;",
    )
    .await?;
    full.fleet.pass().await?;
    assert_eq!(
        full.fleet.setup.manager.starts("docker"),
        Vec::<String>::new(),
        "started on the built-in host"
    );
    let placed: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM workload_placements")
        .fetch_one(full.database())
        .await?;
    assert_eq!(placed, 2, "the machine has the next runner too");
    full.finish().await
}

/// Requests of runners that are gone can't be cancelled now, as when the
/// database stays locked. The rest of the pass goes on: here a live request that
/// waited too long still ends.
#[tokio::test]
async fn a_sweep_that_fails_does_not_end_the_pass() -> Result<()> {
    let full = Full::new(1).await?;
    let database = full.database();
    want(database, 3).await?;
    full.fleet.pass().await?;
    let waiting = waiting_requests(database).await?;
    let [dead, old] = waiting.as_slice() else {
        bail!("two requests wait: {waiting:?}");
    };
    gone(database, &dead.1, "deleted").await?;
    sql(
        database,
        &format!(
            "DROP TRIGGER fleet_operations_immutable_request;
             UPDATE fleet_operations SET created_at=created_at-{} WHERE id='{}';
             CREATE TRIGGER busy BEFORE UPDATE ON workload_intents WHEN NEW.id='{}'
               BEGIN SELECT RAISE(ABORT,'database is locked'); END;",
            11 * MINUTE,
            old.0,
            dead.0
        ),
    )
    .await?;
    full.fleet.fresh().await?;
    fleet::tick(&full.fleet.setup.app).await?;
    assert_eq!(request(database, &dead.0).await?.request, "queued");
    assert_eq!(request(database, &old.0).await?.request, "cancelled");

    sql(database, "DROP TRIGGER busy").await?;
    fleet::tick(&full.fleet.setup.app).await?;
    assert_eq!(request(database, &dead.0).await?.request, "cancelled");
    full.finish().await
}

/// A dead request goes whatever its age, and its runner's row is not written: a
/// deleted runner stays deleted, also when its platform was replaced, and a
/// failed one keeps its reason. A live request keeps its ten minutes, and only
/// then fails its runner.
#[tokio::test]
async fn requests_expire_by_their_runner_and_no_runner_that_is_gone_is_written() -> Result<()> {
    let full = Full::new(1).await?;
    let database = full.database();
    want(database, 6).await?;
    full.fleet.pass().await?;
    let waiting = waiting_requests(database).await?;
    let [young, old, deleted, failed, replaced] = waiting.as_slice() else {
        bail!("five requests wait: {waiting:?}");
    };
    sql(database, "DROP TRIGGER fleet_operations_immutable_request").await?;
    for (id, _) in [old, replaced] {
        sqlx::query("UPDATE fleet_operations SET created_at=created_at-? WHERE id=?")
            .bind(11 * MINUTE)
            .bind(id)
            .execute(database)
            .await?;
    }
    for ((_, runner), status) in [
        (deleted, "deleted"),
        (failed, "failed"),
        (replaced, "deleted"),
    ] {
        gone(database, runner, status).await?;
        sqlx::query("UPDATE runners SET failure_reason='its own',updated_at=7 WHERE id=?")
            .bind(runner)
            .execute(database)
            .await?;
    }
    sqlx::query("UPDATE workload_intents SET reason_code='stale_profile_revision' WHERE id=?")
        .bind(&replaced.0)
        .execute(database)
        .await?;

    full.fleet.fresh().await?;
    fleet::tick(&full.fleet.setup.app).await?;

    assert_eq!(
        request(database, &young.0).await?,
        asked("queued", "starting", None)
    );
    assert_eq!(
        request(database, &old.0).await?,
        asked(
            "cancelled",
            "failed",
            Some("No fleet host had capacity for this runner.")
        )
    );
    for ((id, runner), status) in [
        (deleted, "deleted"),
        (failed, "failed"),
        (replaced, "deleted"),
    ] {
        assert_eq!(
            request(database, id).await?,
            asked("cancelled", status, Some("its own"))
        );
        let updated: i64 = sqlx::query_scalar("SELECT updated_at FROM runners WHERE id=?")
            .bind(runner)
            .fetch_one(database)
            .await?;
        assert_eq!(updated, 7, "a {status} runner was written");
    }
    full.finish().await
}
