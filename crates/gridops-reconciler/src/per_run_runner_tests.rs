//! Runners registered for one workflow run (#409), as whole reconciler passes
//! start, count and remove them.
//!
//! Through the stand-in manager and GitHub of `start_tests` (the built-in
//! host) and the fleet machine of `gitlab_lifecycle_tests::Fleet`, on the real
//! database file. What a runner is for is read from the registration GitHub
//! got, since that alone decides which job the runner can be given.

// Starts that cannot be made, and the limits a pool and a machine keep.
mod blocked_starts;
mod idle_cost;
mod machines_route;
mod mixed_pool;
mod one_for_one;
mod place_kept;
mod plain_behind_runs;
mod queued_jobs;
mod repositories;
mod retried_starts;
mod silent_machines;
pub(super) mod two_pools;
mod unanswered;
mod unconfirmed_removals;
// A warm runner is not swapped for a cold one (#405).
mod warm_runner;
mod who_stays;
mod without_a_host;

use std::collections::{BTreeMap, HashMap};

use super::*;
use gitlab_lifecycle_tests::{Fleet, HOST};
use gridops_core::fleet::protocol::outcomes::FailureCode;
use start_tests::{PASS_LIMIT, Registration, Setup};

pub(super) const LABEL: &str = "self-hosted-linux-fast";
const MINUTE: i64 = 60_000;
/// Longer than any grace period of the clean-up, and shorter than the idle
/// timeout of the pools here (a day), so what goes after it was cleaned up.
const PAST_GRACE: i64 = 10;

impl Registration {
    /// The run in the runner's per-run label; `None` for a plain runner.
    fn run(&self) -> Option<i64> {
        self.labels
            .iter()
            .find_map(|label| label.rsplit_once("--run-")?.1.parse().ok())
    }
}

/// An autoscaling Docker pool for [`LABEL`] on the built-in host, from none to
/// `max` runners, whose idle timeout is a day.
pub(super) fn pool(id: &str, max: i64, created_at: i64) -> String {
    format!(
        r#"INSERT INTO runner_pools (id,installation_id,name,scope,image,provider,providers,labels,docker_image,tart_image,desired_count,min_count,max_count,idle_timeout_minutes,autoscaling_enabled,created_at,updated_at)
             VALUES ('{id}',1,'{id}','organization','runner:latest','docker','["docker"]','["{LABEL}","shared"]','runner:latest','',0,0,{max},1440,1,{created_at},{created_at});"#
    )
}

pub(super) const REPOSITORIES: &str = "INSERT INTO repositories (id,installation_id,owner,name,full_name,private,default_branch,html_url,last_synced_at,created_at,updated_at)
      VALUES (10,1,'octo-org','app','octo-org/app',0,'main','https://github.com/octo-org/app',1,1,1),
             (11,1,'octo-org','web','octo-org/web',0,'main','https://github.com/octo-org/web',1,1,1);";

/// `Setup` with its own two pools wanting nothing and `extra` (SQL) applied.
async fn setup(extra: &str) -> Result<Setup> {
    Setup::new(
        &format!(
            "UPDATE runner_pools SET desired_count=0 WHERE id IN ('pool-mac','pool-linux'); {REPOSITORIES} {extra}"
        ),
        tart_lane::SLOT_WATCH_INTERVAL,
    )
    .await
}

pub(super) async fn sql(database: &SqlitePool, sql: &str) -> Result<()> {
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql.to_owned()))
        .execute(database)
        .await?;
    Ok(())
}

/// Switches the per-run setting of every pool.
pub(super) async fn switch(database: &SqlitePool, on: bool) -> Result<()> {
    sql(
        database,
        &format!("UPDATE runner_pools SET per_run_runners={}", i64::from(on)),
    )
    .await
}

/// Run `id` in repository 10.
pub(super) fn run(id: i64, event: &str, branch: &str) -> String {
    let created = now_millis() - 60 * MINUTE;
    format!(
        "INSERT INTO workflow_runs (id,repository_id,workflow_name,run_number,event,status,head_branch,head_sha,html_url,github_created_at,github_updated_at,created_at,updated_at)
           VALUES ({id},10,'CI',1,'{event}','in_progress','{branch}','abc','https://github.com/octo-org/app/actions/runs/{id}',{created},{created},{created},{created});"
    )
}

/// A job of `run` that has waited `minutes` for `label`.
pub(super) fn job(id: i64, run: i64, minutes: i64, label: &str) -> String {
    let queued = now_millis() - minutes * MINUTE;
    format!(
        r#"INSERT INTO workflow_jobs (id,run_id,name,status,labels,html_url,created_at,updated_at)
             VALUES ({id},{run},'job-{id}','queued','["{label}"]','https://github.com/octo-org/app/actions/runs/{run}/job/{id}',{queued},{queued});"#
    )
}

pub(super) fn per_run(run: i64) -> String {
    format!("{LABEL}--run-{run}")
}

/// Run `id` with `jobs` jobs that have waited `minutes` for its own label.
fn waiting_run(id: i64, jobs: i64, minutes: i64) -> String {
    let jobs = (0..jobs)
        .map(|index| job(id * 10 + index, id, minutes, &per_run(id)))
        .collect::<String>();
    format!("{}{jobs}", run(id, "pull_request", "topic"))
}

/// GitHub cancelled a job just now.
async fn cancel(database: &SqlitePool, job: i64) -> Result<()> {
    let now = now_millis();
    sql(
        database,
        &format!(
            "UPDATE workflow_jobs SET status='completed',conclusion='cancelled',completed_at={now},updated_at={now} WHERE id={job}"
        ),
    )
    .await
}

/// Lets `minutes` pass for everything recorded about pools, runs, jobs and
/// runners: every time in those tables moves that far into the past.
pub(super) async fn later(database: &SqlitePool, minutes: i64) -> Result<()> {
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

/// Lets `minutes` pass on `tokio`'s clock, on which the reconciler counts how
/// long GitHub has shown a runner the way it does (#405).
async fn the_clock_moves(minutes: u64) {
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(minutes * 60)).await;
    tokio::time::resume();
}

/// GitHub shows the machines' runners in service as `status` and `busy` from now
/// on; answers their ids.
async fn github_shows(setup: &Setup, status: &str, busy: bool) -> Result<Vec<String>> {
    let runners: Vec<(String, String, i64, String)> = sqlx::query_as(
        "SELECT r.id,r.name,r.github_runner_id,
                CASE WHEN repo.id IS NULL THEN '/orgs/octo-org' ELSE '/repos/'||repo.full_name END
           FROM runners r LEFT JOIN repositories repo ON repo.id=r.target_repository_id
          WHERE r.deleted_at IS NULL AND r.github_runner_id IS NOT NULL
            AND EXISTS (SELECT 1 FROM workload_intents own WHERE own.workload_id=r.id)",
    )
    .fetch_all(&setup.app.database)
    .await?;
    let mut answers = setup
        .github_registrations
        .runner_answers
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    Ok(runners
        .into_iter()
        .map(|(id, name, github, owner)| {
            answers.insert(
                format!("{owner}/actions/runners/{github}"),
                (
                    200,
                    json!({ "id": github, "name": name, "os": "Linux", "status": status, "busy": busy, "labels": [] }),
                ),
            );
            id
        })
        .collect())
}

/// Passes have seen for three minutes that the machines' runners in service
/// listen for jobs and have none. Without that no waiting work gets the place of
/// one (#405).
pub(super) async fn seen_listening(setup: &Setup) -> Result<()> {
    for runner in github_shows(setup, "online", false).await? {
        setup
            .app
            .sightings
            .note(&runner, sightings::Shown::Listening);
    }
    the_clock_moves(3).await;
    Ok(())
}

async fn pass(setup: &Setup) -> Result<()> {
    tokio::time::timeout(PASS_LIMIT, run_pass(&setup.app)).await?;
    Ok(())
}

/// What each runner registered so far is for, in order: a run, or `None` for
/// a plain runner.
fn registered(setup: &Setup) -> Vec<Option<i64>> {
    setup
        .github_registrations
        .accepted()
        .iter()
        .map(Registration::run)
        .collect()
}

/// The row of a registered runner.
#[derive(Clone, Debug, FromRow)]
struct Row {
    id: String,
    status: String,
    deleted: bool,
    github_runner_id: Option<i64>,
}

async fn row(database: &SqlitePool, registration: &Registration) -> Result<Row> {
    sqlx::query_as(
        "SELECT id,status,deleted_at IS NOT NULL AS deleted,github_runner_id FROM runners WHERE name=?",
    )
    .bind(&registration.name)
    .fetch_one(database)
    .await
    .context("the registered runner's row")
}

/// How many registered runners are still in service, by what they are for.
async fn in_service(setup: &Setup) -> Result<BTreeMap<Option<i64>, usize>> {
    let mut live = BTreeMap::new();
    for registration in setup.github_registrations.accepted() {
        let row = row(&setup.app.database, &registration).await?;
        if !row.deleted && row.status != "failed" {
            *live.entry(registration.run()).or_default() += 1;
        }
    }
    Ok(live)
}

/// The labels, lower case and sorted, that a registration must have: GitHub's
/// system labels and `label`, nothing else.
fn exactly(system: [&str; 3], label: &str) -> Vec<String> {
    let mut labels = [system.as_slice(), &[label]]
        .concat()
        .into_iter()
        .map(str::to_lowercase)
        .collect::<Vec<_>>();
    labels.sort();
    labels
}

fn sorted(labels: &[String]) -> Vec<String> {
    let mut labels = labels
        .iter()
        .map(|label| label.to_lowercase())
        .collect::<Vec<_>>();
    labels.sort();
    labels
}

// ---------------------------------------------------------------------------
// Registration
// ---------------------------------------------------------------------------

/// A job that asks for its run's label gets a runner with that label and
/// GitHub's system labels only: neither the pool's own labels nor the shared
/// `self-hosted-linux` / `self-hosted-macos`. On Docker and on Tart, and with
/// the pool's setting off too, so switching it off strands no waiting job.
#[tokio::test]
async fn a_per_run_job_gets_a_runner_with_only_its_runs_label() -> Result<()> {
    for on in [true, false] {
        for provider in ["docker", "tart"] {
            let setup = setup(&format!("{}{}", pool("ci", 5, 9), waiting_run(100, 1, 1))).await?;
            let database = &setup.app.database;
            if provider == "tart" {
                sql(database, "UPDATE runner_pools SET provider='tart',providers='[\"tart\"]',tart_image='base',image='base' WHERE id='ci'").await?;
                setup.manager.tart_gate.add_permits(1);
            }
            switch(database, on).await?;
            pass(&setup).await?;
            if provider == "tart" {
                setup.tart_start_ended().await?;
            }

            let accepted = setup.github_registrations.accepted();
            let what = format!("{provider}, setting on: {on}: {accepted:?}");
            assert_eq!(accepted.len(), 1, "one runner is registered; {what}");
            assert_eq!(
                sorted(&accepted[0].labels),
                exactly(gridops_core::runner_system_labels(provider), &per_run(100)),
                "{what}"
            );
            assert!(
                accepted[0].name.starts_with("ci-"),
                "workflows rely on names starting with the pool's; {what}"
            );
            setup.finish().await?;
        }
    }
    Ok(())
}

/// A pool whose runners register themselves with a token: the labels are the
/// ones the manager is told, and the runner adds GitHub's system labels.
#[tokio::test]
async fn a_token_registered_per_run_runner_is_given_only_its_runs_label() -> Result<()> {
    let setup = setup(&format!("{}{}", pool("ci", 5, 9), waiting_run(100, 1, 1))).await?;
    sql(
        &setup.app.database,
        "UPDATE runner_pools SET ephemeral=0,mode='persistent' WHERE id='ci'",
    )
    .await?;
    switch(&setup.app.database, true).await?;
    pass(&setup).await?;

    let bodies = setup.manager.bodies();
    assert_eq!(bodies.len(), 1, "one runner is started: {bodies:?}");
    assert!(bodies[0]["registrationToken"].is_string(), "{}", bodies[0]);
    let mut labels: Vec<String> = serde_json::from_value(bodies[0]["labels"].clone())?;
    labels.retain(|label| !gridops_core::is_runner_system_label(label));
    assert_eq!(labels, [per_run(100)]);
    setup.finish().await
}

/// A pool of repositories registers a per-run runner in the run's own
/// repository, however many jobs another repository has waiting: anywhere
/// else no job could ever be given to it.
#[tokio::test]
async fn a_repository_pools_per_run_runner_is_registered_in_the_runs_repository() -> Result<()> {
    let setup = setup(&format!(
        "{}{}{}
         UPDATE runner_pools SET scope='repository',repository_id=10 WHERE id='ci';
         INSERT INTO runner_pool_repositories (pool_id,repository_id,created_at) VALUES ('ci',10,1),('ci',11,2);
         UPDATE workflow_runs SET repository_id=11 WHERE id=101;",
        pool("ci", 1, 9),
        waiting_run(100, 3, 1),
        waiting_run(101, 1, 5),
    ))
    .await?;
    switch(&setup.app.database, true).await?;
    pass(&setup).await?;
    let accepted = setup
        .github_registrations
        .accepted()
        .iter()
        .map(|registration| (registration.target.clone(), registration.run()))
        .collect::<Vec<_>>();
    assert_eq!(accepted, [("repos/octo-org/web".to_owned(), Some(101))]);
    setup.finish().await
}

// ---------------------------------------------------------------------------
// Order
// ---------------------------------------------------------------------------

/// The issue's first "Done when": with more jobs waiting than room, no run
/// gets a runner while an older run has a job waiting without one. The
/// youngest is a re-run: its run is the oldest, but its jobs have waited
/// least, so it doesn't jump the queue.
#[tokio::test]
async fn the_run_that_has_waited_longest_gets_all_its_runners_first() -> Result<()> {
    let setup = setup(&format!(
        "{}{}{}{}{}
         UPDATE workflow_runs SET run_attempt=2,created_at=1,github_created_at=1 WHERE id=100;
         UPDATE workflow_jobs SET status='completed',conclusion='failure',created_at=1 WHERE id=1009;",
        pool("ci", 3, 9),
        waiting_run(100, 1, 1),
        job(1009, 100, 1, &per_run(100)),
        waiting_run(101, 1, 3),
        waiting_run(102, 2, 5),
    ))
    .await?;
    switch(&setup.app.database, true).await?;
    pass(&setup).await?;
    assert_eq!(registered(&setup), [Some(102), Some(102), Some(101)]);
    pass(&setup).await?;
    assert_eq!(registered(&setup).len(), 3, "the pool is at its maximum");
    setup.finish().await
}

/// With the setting on, merge-queue runs and runs that have waited past the
/// pool's priority window (its `priorityWaitMinutes`, 10 unless set) come first, by age among
/// themselves; then the others by age. What makes a merge-queue run is the
/// event GitHub gives it: a push to a branch named like the queue's gains
/// nothing, and a run known only from its job is an ordinary one until its
/// event arrives. With the setting off it is by age alone, as today.
#[tokio::test]
async fn merge_queue_runs_and_long_waits_go_before_other_runs() -> Result<()> {
    const PAST_WINDOW: i64 = 100;
    const FAKED: i64 = 101;
    const PULL_REQUEST: i64 = 102;
    const UNKNOWN: i64 = 103;
    const MERGE_QUEUE: i64 = 104;
    for (on, window, expected) in [
        (true, None, [PAST_WINDOW, MERGE_QUEUE, FAKED]),
        (true, Some(2), [PAST_WINDOW, FAKED, PULL_REQUEST]),
        (false, None, [PAST_WINDOW, FAKED, PULL_REQUEST]),
    ] {
        let runs = [
            (PAST_WINDOW, "pull_request", "topic", 11),
            (FAKED, "push", "gh-readonly-queue/main/pr-1-abc", 5),
            (PULL_REQUEST, "pull_request", "topic", 4),
            (UNKNOWN, "unknown", "", 3),
            (
                MERGE_QUEUE,
                "merge_group",
                "gh-readonly-queue/main/pr-2-abc",
                1,
            ),
        ]
        .map(|(id, event, branch, minutes)| {
            format!(
                "{}{}",
                run(id, event, branch),
                job(id, id, minutes, &per_run(id))
            )
        })
        .concat();
        let setup = setup(&format!("{}{runs}", pool("ci", 3, 9))).await?;
        let database = &setup.app.database;
        switch(database, on).await?;
        if let Some(minutes) = window {
            sqlx::query("INSERT INTO runner_pool_priorities (pool_id,wait_minutes,updated_at) VALUES ('ci',?,1)")
                .bind(minutes)
                .execute(database)
                .await?;
        }
        pass(&setup).await?;
        assert_eq!(
            registered(&setup),
            expected.map(Some),
            "setting on: {on}, priority window: {window:?}"
        );
        if on && window.is_none() {
            // GitHub's own word on the run arrives, and a place frees.
            sql(database, "UPDATE workflow_runs SET event='merge_group' WHERE id=103; UPDATE runner_pools SET max_count=4 WHERE id='ci'").await?;
            pass(&setup).await?;
            assert_eq!(registered(&setup).last(), Some(&Some(UNKNOWN)));
        }
        setup.finish().await?;
    }
    Ok(())
}

/// Jobs that ask for the plain label and jobs that ask for their run's share
/// a pool's room by one order, so neither kind starves the other. A plain job
/// gets the plain runner it gets today.
#[tokio::test]
async fn plain_and_per_run_jobs_share_the_pool_by_age() -> Result<()> {
    for on in [true, false] {
        let setup = setup(&format!(
            "{}{}{}{}{}{}",
            pool("ci", 3, 9),
            run(200, "pull_request", "topic"),
            job(2000, 200, 5, LABEL),
            waiting_run(100, 1, 4),
            job(2001, 200, 3, LABEL),
            waiting_run(101, 1, 2),
        ))
        .await?;
        switch(&setup.app.database, on).await?;
        pass(&setup).await?;
        assert_eq!(
            registered(&setup),
            [None, Some(100), None],
            "setting on: {on}"
        );
        let plain = &setup.github_registrations.accepted()[0];
        assert_eq!(
            plain.labels,
            effective_runner_labels("docker", &[LABEL.to_owned(), "shared".to_owned()], false)
        );
        sql(
            &setup.app.database,
            "UPDATE runner_pools SET max_count=4 WHERE id='ci'",
        )
        .await?;
        pass(&setup).await?;
        assert_eq!(registered(&setup).last(), Some(&Some(101)));
        setup.finish().await?;
    }
    Ok(())
}

/// With no per-run label waiting the setting changes nothing: the same
/// owners, desired counts, runners and labels as before #409, which are
/// spelled out here. The merge-queue job is the youngest, so an order applied
/// to plain jobs alone would show.
#[tokio::test]
async fn a_queue_without_per_run_labels_is_served_as_before_whatever_the_setting() -> Result<()> {
    for on in [false, true] {
        let setup = setup(&format!(
            "{}{} UPDATE runner_pools SET choose_last=1 WHERE id='overflow';
             {}{}{}{}{}{}",
            pool("overflow", 5, 8),
            pool("ci", 2, 9),
            run(200, "pull_request", "topic"),
            job(2000, 200, 5, LABEL),
            run(201, "pull_request", "topic"),
            job(2010, 201, 4, "shared"),
            run(202, "merge_group", "gh-readonly-queue/main/pr-1-abc"),
            job(2020, 202, 1, LABEL),
        ))
        .await?;
        let database = &setup.app.database;
        // One busy runner, so `ci` has room for one job only.
        sql(database, "INSERT INTO runners (id,pool_id,name,status,busy,created_at,updated_at) VALUES ('busy','ci','busy','busy',1,1,1)").await?;
        switch(database, on).await?;
        pass(&setup).await?;

        let owners = gridops_core::queued_job_ownership(database)
            .await?
            .into_iter()
            .map(|owner| (owner.job_id, owner.pool_id))
            .collect::<Vec<_>>();
        assert_eq!(
            owners,
            [(2000, "ci"), (2010, "overflow"), (2020, "overflow")]
                .map(|(job, pool)| (job, pool.to_owned())),
            "setting on: {on}"
        );
        let runners: Vec<(String, i64, i64)> = sqlx::query_as(
            "SELECT p.id,p.desired_count,(SELECT COUNT(*) FROM runners r WHERE r.pool_id=p.id AND r.deleted_at IS NULL)
               FROM runner_pools p WHERE p.id IN ('ci','overflow') ORDER BY p.id",
        )
        .fetch_all(database)
        .await?;
        assert_eq!(
            runners,
            [("ci".to_owned(), 2, 2), ("overflow".to_owned(), 2, 2)],
            "setting on: {on}"
        );
        for registration in setup.github_registrations.accepted() {
            assert_eq!(
                registration.labels,
                effective_runner_labels("docker", &[LABEL.to_owned(), "shared".to_owned()], false),
                "setting on: {on}"
            );
        }
        setup.finish().await?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Count
// ---------------------------------------------------------------------------

/// A run gets one runner per waiting job, whatever the pool's scale factor,
/// and a per-run runner is not one of the pool's minimum: that stays a plain
/// runner, and no per-run runner is ever kept warm.
#[tokio::test]
async fn a_run_gets_one_runner_per_waiting_job_beside_the_pools_plain_minimum() -> Result<()> {
    for (minimum, expected) in [
        (0, BTreeMap::from([(Some(100), 1)])),
        (1, BTreeMap::from([(None, 1), (Some(100), 1)])),
    ] {
        let setup = setup(&format!(
            "{}{} UPDATE runner_pools SET queue_scale_factor=3,min_count={minimum},desired_count={minimum} WHERE id='ci';",
            pool("ci", 9, 9),
            waiting_run(100, 1, 1),
        ))
        .await?;
        let database = &setup.app.database;
        switch(database, true).await?;
        for _ in 0..3 {
            pass(&setup).await?;
        }
        assert_eq!(in_service(&setup).await?, expected, "minimum {minimum}");

        cancel(database, 1000).await?;
        later(database, PAST_GRACE).await?;
        for _ in 0..3 {
            pass(&setup).await?;
        }
        let plain = BTreeMap::from([(None, minimum)]);
        assert_eq!(
            in_service(&setup).await?,
            if minimum == 0 { BTreeMap::new() } else { plain },
            "minimum {minimum}, with nothing waiting"
        );
        setup.finish().await?;
    }
    Ok(())
}

/// One run asks for two labels of a pool. A runner carries one label only, so
/// the idle runner of a cancelled job must not count as being on the way for a
/// job that asks for the other: that job would wait for ever.
#[tokio::test]
async fn a_runner_for_one_label_of_a_run_does_not_cover_a_job_that_asks_for_another() -> Result<()>
{
    let setup = setup(&format!("{}{}", pool("ci", 5, 9), waiting_run(100, 1, 5))).await?;
    let database = &setup.app.database;
    switch(database, true).await?;
    pass(&setup).await?;
    assert_eq!(registered(&setup), [Some(100)]);
    cancel(database, 1000).await?;
    sql(database, &job(1001, 100, 1, "shared--run-100")).await?;
    for _ in 0..3 {
        pass(&setup).await?;
    }
    let labels = setup
        .github_registrations
        .accepted()
        .iter()
        .map(|registration| {
            let mut labels = registration.labels.clone();
            labels.retain(|label| !gridops_core::is_runner_system_label(label));
            labels.concat()
        })
        .collect::<Vec<_>>();
    assert_eq!(labels, [per_run(100), "shared--run-100".to_owned()]);
    setup.finish().await
}

/// Two pools carry one label, one with the setting on and one with it off.
/// Every job gets a runner, and when the jobs move to the other pool the run
/// gets no second one there: the count is per run, over every pool.
#[tokio::test]
async fn runners_on_the_way_in_one_pool_count_for_the_run_in_every_pool() -> Result<()> {
    let setup = setup(&format!(
        "{}{}{}{} UPDATE runner_pools SET choose_first=1,paused=1 WHERE id='pool-a';",
        pool("pool-a", 2, 9),
        pool("pool-b", 5, 8),
        waiting_run(100, 2, 5),
        waiting_run(101, 1, 3),
    ))
    .await?;
    let database = &setup.app.database;
    switch(database, true).await?;
    sql(
        database,
        "UPDATE runner_pools SET per_run_runners=0 WHERE id='pool-b'",
    )
    .await?;
    let expected = BTreeMap::from([(Some(100), 2), (Some(101), 1)]);
    pass(&setup).await?;
    assert_eq!(in_service(&setup).await?, expected, "started in pool-b");

    // `pool-a` is chosen first from now on, and has no runner of its own.
    sql(
        database,
        "UPDATE runner_pools SET paused=0 WHERE id='pool-a'",
    )
    .await?;
    for _ in 0..3 {
        pass(&setup).await?;
    }
    assert_eq!(
        in_service(&setup).await?,
        expected,
        "started again in pool-a"
    );
    setup.finish().await
}

/// Two reconciler processes decide at the same moment that the same jobs need
/// runners: their passes are held where both have asked the manager for
/// capacity and neither has recorded a runner. Of three jobs each round takes
/// two, so in the second both decide on the last one. Between them they start
/// three, and give back the capacity they don't use.
#[tokio::test]
async fn two_passes_at_once_start_no_more_runners_than_the_run_has_jobs() -> Result<()> {
    let setup = setup(&format!("{}{}", pool("ci", 9, 9), waiting_run(100, 3, 1))).await?;
    switch(&setup.app.database, true).await?;
    let other = setup.second_reconciler().await?;
    let meet = Arc::new(tokio::sync::Barrier::new(2));
    let hold = |meet| {
        *setup
            .manager
            .admissions_meet
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = meet;
    };
    hold(Some(meet));
    tokio::time::timeout(PASS_LIMIT * 2, async {
        tokio::join!(run_pass(&setup.app), run_pass(&other))
    })
    .await?;
    hold(None);
    pass(&setup).await?;

    assert_eq!(registered(&setup), [Some(100); 3]);
    let given_back = setup
        .manager
        .other_requests()
        .iter()
        .filter(|request| request.starts_with("DELETE /v1/admissions/"))
        .count();
    assert_eq!(
        setup.manager.admissions("docker").len() - given_back,
        3,
        "capacity is still reserved for a runner that was not started"
    );
    other.database.close().await;
    setup.finish().await
}

/// A pool being deleted starts no per-run runner, even in a pass that loaded
/// it before (#402).
#[tokio::test]
async fn a_pool_being_deleted_starts_no_per_run_runner() -> Result<()> {
    let setup = setup(&format!("{}{}", pool("ci", 9, 9), waiting_run(100, 1, 5))).await?;
    let database = &setup.app.database;
    switch(database, true).await?;
    pass(&setup).await?;
    assert_eq!(registered(&setup), [Some(100)], "before the deletion");

    sql(
        database,
        &format!(
            "{} UPDATE runner_pools SET desired_count=5 WHERE id='ci'",
            waiting_run(101, 1, 3)
        ),
    )
    .await?;
    let loaded = load_pool(database, "ci").await?.context("the pool")?;
    let listed =
        manager_request::<ManagerRunners>(&setup.app, Method::GET, MANAGER_RUNNER_LIST, None)
            .await?;
    sql(
        database,
        "UPDATE runner_pools SET state='deleting' WHERE id='ci'",
    )
    .await?;
    reconcile_pool(
        &setup.app,
        &loaded,
        &ManagerView::from_list(listed),
        false,
        true,
        PassKind::Normal,
    )
    .await?;
    let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM runners WHERE pool_id='ci'")
        .fetch_one(database)
        .await?;
    assert_eq!((registered(&setup).len(), rows), (1, 1));
    setup.finish().await
}

// ---------------------------------------------------------------------------
// No job waits for ever
// ---------------------------------------------------------------------------

/// A run whose runner is gone gets another for the job still waiting: the
/// runner died after it registered; GitHub handed its job back to the queue;
/// or `GridOps` stopped after it recorded the runner and before it registered
/// it, so no container ever stood behind the row.
#[tokio::test]
async fn a_run_whose_runner_is_gone_gets_another() -> Result<()> {
    for how in ["died", "job handed back", "restart before registration"] {
        let setup = setup(&format!("{}{}", pool("ci", 1, 9), waiting_run(100, 1, 1))).await?;
        let database = &setup.app.database;
        switch(database, true).await?;
        pass(&setup).await?;
        assert_eq!(registered(&setup), [Some(100)], "{how}: the first runner");
        let first = row(database, &setup.github_registrations.accepted()[0]).await?;
        match how {
            "died" => assert!(setup.manager.exit(&first.id, None)),
            "job handed back" => {
                sql(database, "UPDATE workflow_jobs SET status='in_progress'; UPDATE runners SET busy=1,status='busy',current_job_id=1000").await?;
                pass(&setup).await?;
                assert_eq!(registered(&setup).len(), 1, "{how}: while the job runs");
                sql(database, "UPDATE workflow_jobs SET status='queued'").await?;
                assert!(setup.manager.exit(&first.id, None));
            }
            _ => {
                setup
                    .manager
                    .running
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clear();
                sql(database, "UPDATE runners SET status='starting',container_id=NULL,container_name=NULL,github_runner_id=NULL,registered_at=NULL,last_heartbeat_at=NULL").await?;
                // Twice the time a fleet runner has to register.
                later(database, 20).await?;
            }
        }
        pass(&setup).await?;
        pass(&setup).await?;
        assert_eq!(registered(&setup), [Some(100), Some(100)], "{how}");
        assert_eq!(
            in_service(&setup).await?,
            BTreeMap::from([(Some(100), 1)]),
            "{how}"
        );
        setup.finish().await?;
    }
    Ok(())
}

/// With every webhook missed, the periodic sync alone finds a waiting per-run
/// job, and later that its run was cancelled, so its idle runner goes.
#[tokio::test]
async fn the_periodic_sync_finds_a_per_run_job_and_the_end_of_its_run() -> Result<()> {
    let setup = setup(&pool("ci", 5, 9)).await?;
    let database = &setup.app.database;
    switch(database, true).await?;
    let sync = async |status: &str, job_status: &str, conclusion: Option<&str>| {
        let run = json!({
            "id": 100, "workflow_id": 3, "name": "CI", "display_title": null, "run_number": 1,
            "run_attempt": 1, "event": "pull_request", "status": status, "conclusion": conclusion,
            "head_branch": "topic", "head_sha": "abc", "actor": null,
            "html_url": "https://github.com/octo-org/app/actions/runs/100", "run_started_at": null,
            "created_at": "2026-12-01T14:00:00Z", "updated_at": "2026-12-01T14:00:00Z",
        });
        let job = json!({
            "id": 1000, "run_id": 100, "run_attempt": 1, "name": "test", "status": job_status,
            "conclusion": conclusion, "labels": [per_run(100)],
            "html_url": "https://github.com/octo-org/app/actions/runs/100/job/1000",
            "started_at": null, "completed_at": null,
        });
        *setup
            .github_registrations
            .pages
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = HashMap::from([
            (
                "/repos/octo-org/app/actions/runs?per_page=50".to_owned(),
                json!({ "total_count": 1, "workflow_runs": [run] }),
            ),
            (
                "/repos/octo-org/app/actions/runs/100/jobs?filter=all&per_page=100&page=1"
                    .to_owned(),
                json!({ "total_count": 1, "jobs": [job] }),
            ),
        ]);
        sql(
            database,
            "DELETE FROM settings WHERE key='lastGithubSyncAt'",
        )
        .await?;
        maybe_sync_github(&setup.app).await
    };

    sync("queued", "queued", None).await?;
    let synced: Vec<(i64, String)> = sqlx::query_as("SELECT id,status FROM workflow_jobs")
        .fetch_all(database)
        .await?;
    assert_eq!(synced, [(1000, "queued".to_owned())], "the setup");
    pass(&setup).await?;
    assert_eq!(registered(&setup), [Some(100)]);

    sync("completed", "completed", Some("cancelled")).await?;
    later(database, PAST_GRACE).await?;
    pass(&setup).await?;
    assert_eq!(in_service(&setup).await?, BTreeMap::new());
    setup.finish().await
}

// ---------------------------------------------------------------------------
// Clean-up
// ---------------------------------------------------------------------------

/// A runner that was removed is gone everywhere: its row, its registration at
/// GitHub and its container.
async fn assert_removed(setup: &Setup, registration: &Registration, what: &str) -> Result<()> {
    let row = row(&setup.app.database, registration).await?;
    assert!(row.deleted, "{what}: still {}", row.status);
    let removals = setup
        .github_removals
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let github = row.github_runner_id.context("its GitHub id")?;
    assert!(
        removals.contains(&format!("/orgs/octo-org/actions/runners/{github}")),
        "{what}: still registered at GitHub ({removals:?})"
    );
    let container = format!("ctr-{}", row.id);
    assert!(
        setup.manager.removed().contains(&container),
        "{what}: its container is still there"
    );
    Ok(())
}

/// The issue's second "Done when": when a run is cancelled, its idle runner is
/// removed and its place goes to the next run. Not at once: a job event may
/// still be on its way, so a run that stopped waiting a moment ago keeps its
/// runner.
#[tokio::test]
async fn a_cancelled_runs_idle_runner_makes_room_for_the_next_run() -> Result<()> {
    let setup = setup(&format!(
        "{}{}{}",
        pool("ci", 1, 9),
        waiting_run(100, 1, 5),
        waiting_run(101, 1, 3),
    ))
    .await?;
    let database = &setup.app.database;
    switch(database, true).await?;
    pass(&setup).await?;
    assert_eq!(registered(&setup), [Some(100)]);
    // Connected long ago, so only the run's own grace period is in question.
    later(database, PAST_GRACE).await?;
    cancel(database, 1000).await?;
    pass(&setup).await?;
    assert_eq!(
        in_service(&setup).await?,
        BTreeMap::from([(Some(100), 1)]),
        "removed the moment its run stopped waiting"
    );

    later(database, PAST_GRACE).await?;
    pass(&setup).await?;
    pass(&setup).await?;
    assert_removed(
        &setup,
        &setup.github_registrations.accepted()[0],
        "the cancelled run's runner",
    )
    .await?;
    assert_eq!(in_service(&setup).await?, BTreeMap::from([(Some(101), 1)]));
    setup.finish().await
}

/// A run whose jobs are all taken needs no other runner: the idle one goes.
/// The one that took the job stays, and so does one that a job names but that
/// is not marked busy, which is what a missed `in_progress` event or GitHub's
/// own delay looks like (#405).
#[tokio::test]
async fn only_a_runner_no_job_was_given_to_is_removed_when_a_runs_jobs_are_taken() -> Result<()> {
    for marked_busy in [true, false] {
        let setup = setup(&format!(
            "{}{}{}",
            pool("ci", 2, 9),
            waiting_run(100, 2, 5),
            waiting_run(101, 1, 3),
        ))
        .await?;
        let database = &setup.app.database;
        switch(database, true).await?;
        pass(&setup).await?;
        assert_eq!(registered(&setup), [Some(100), Some(100)]);
        let accepted = setup.github_registrations.accepted();
        let taken = row(database, &accepted[0]).await?;

        cancel(database, 1001).await?;
        sqlx::query("UPDATE workflow_jobs SET status='in_progress',runner_name=?,runner_id=?,started_at=updated_at WHERE id=1000")
            .bind(&accepted[0].name)
            .bind(taken.github_runner_id)
            .execute(database)
            .await?;
        if marked_busy {
            sqlx::query("UPDATE runners SET busy=1,status='busy',current_job_id=1000 WHERE id=?")
                .bind(&taken.id)
                .execute(database)
                .await?;
        }
        later(database, PAST_GRACE).await?;
        for _ in 0..3 {
            pass(&setup).await?;
        }
        let what = format!("marked busy: {marked_busy}");
        assert_removed(&setup, &accepted[1], &what).await?;
        let kept = row(database, &accepted[0]).await?;
        assert!(
            !kept.deleted && kept.status != "failed",
            "{what}: the runner with the job was removed ({})",
            kept.status
        );
        assert_eq!(registered(&setup).last(), Some(&Some(101)), "{what}");
        setup.finish().await?;
    }
    Ok(())
}

/// Only a run's own runner takes its jobs, so an idle plain runner no job
/// needs gives its place to a waiting run, even one of the pool's minimum,
/// and the minimum comes back once the run is done. A runner a job names is
/// not idle, though GitHub does not show it as busy yet (#405): it stays.
#[tokio::test]
async fn an_idle_plain_runner_makes_room_for_a_run_unless_a_job_names_it() -> Result<()> {
    for named in [false, true] {
        let setup = setup(&format!(
            "{} UPDATE runner_pools SET min_count=1,desired_count=1 WHERE id='ci';",
            pool("ci", 1, 9),
        ))
        .await?;
        let database = &setup.app.database;
        switch(database, true).await?;
        pass(&setup).await?;
        assert_eq!(registered(&setup), [None], "the pool's minimum");
        let plain = setup.github_registrations.accepted()[0].clone();
        later(database, PAST_GRACE).await?;
        if named {
            sql(
                database,
                &format!(
                    "{}{} UPDATE workflow_jobs SET status='in_progress',runner_name='{}',runner_id={},started_at=updated_at WHERE id=2000",
                    run(200, "pull_request", "topic"),
                    job(2000, 200, 1, LABEL),
                    plain.name,
                    row(database, &plain)
                        .await?
                        .github_runner_id
                        .context("its GitHub id")?,
                ),
            )
            .await?;
        }
        sql(database, &waiting_run(100, 1, 1)).await?;
        pass(&setup).await?;
        pass(&setup).await?;

        if named {
            let kept = row(database, &plain).await?;
            assert!(
                !kept.deleted && kept.status != "failed",
                "a runner a job was given to was removed"
            );
            assert_eq!(registered(&setup), [None], "the pool is full");
        } else {
            assert_removed(&setup, &plain, "the idle plain runner").await?;
            assert_eq!(registered(&setup), [None, Some(100)]);
            cancel(database, 1000).await?;
            later(database, PAST_GRACE).await?;
            for _ in 0..3 {
                pass(&setup).await?;
            }
            assert_eq!(
                in_service(&setup).await?,
                BTreeMap::from([(None, 1)]),
                "the minimum is back"
            );
        }
        setup.finish().await?;
    }
    Ok(())
}

/// An operator lowers the maximum under a pool's idle runners while a run
/// waits: no pass starts a runner over the new maximum, not even in a place it
/// has just freed, and `max_count = 0` starts nothing. Below the maximum the
/// run then gets every place.
#[tokio::test]
async fn a_pool_lowered_below_its_runners_starts_none_over_the_new_maximum() -> Result<()> {
    for max in [0, 1, 2] {
        let setup = setup(&format!(
            "{} UPDATE runner_pools SET min_count=3,desired_count=3 WHERE id='ci';",
            pool("ci", 3, 9),
        ))
        .await?;
        let database = &setup.app.database;
        switch(database, true).await?;
        pass(&setup).await?;
        assert_eq!(registered(&setup), [None; 3], "max {max}: the setup");
        later(database, PAST_GRACE).await?;
        sql(
            database,
            &format!(
                "UPDATE runner_pools SET min_count=0,max_count={max} WHERE id='ci'; {}",
                waiting_run(100, 3, 1)
            ),
        )
        .await?;
        for round in 1..=4 {
            pass(&setup).await?;
            let live = in_service(&setup).await?;
            assert!(
                live.values().sum::<usize>() <= max,
                "max {max}, pass {round}: {live:?}"
            );
            if round >= 2 {
                let expected = (max > 0).then_some((Some(100), max));
                assert_eq!(
                    live,
                    expected.into_iter().collect(),
                    "max {max}, pass {round}"
                );
            }
        }
        setup.finish().await?;
    }
    Ok(())
}

/// A full pool's desired count cannot hold the plain share beside the per-run
/// one, so every pass takes it out and raises it again. Only a rise of the
/// pool's whole count is recorded, or both logs grow with every pass.
#[tokio::test]
async fn a_full_pool_records_an_autoscale_once_and_not_on_every_pass() -> Result<()> {
    for plain_job_waits in [true, false] {
        let plain = if plain_job_waits {
            format!(
                "{}{}",
                run(200, "pull_request", "topic"),
                job(2000, 200, 1, LABEL)
            )
        } else {
            String::new()
        };
        let setup = setup(&format!(
            "{}{}{plain}",
            pool("ci", 2, 9),
            waiting_run(100, 2, 5),
        ))
        .await?;
        let database = &setup.app.database;
        switch(database, true).await?;
        for round in 1..=6 {
            pass(&setup).await?;
            let records: (i64, i64) = sqlx::query_as(
                "SELECT (SELECT COUNT(*) FROM audit_events WHERE action='runner_pool.autoscaled'),
                        (SELECT COUNT(*) FROM runner_events WHERE event='Autoscale requested')",
            )
            .fetch_one(database)
            .await?;
            let expected = i64::from(plain_job_waits);
            assert_eq!(
                records,
                (expected, expected),
                "audits and events after pass {round}, plain job waiting: {plain_job_waits}"
            );
        }
        assert_eq!(registered(&setup), [Some(100), Some(100)], "a full pool");
        setup.finish().await?;
    }
    Ok(())
}

/// A paused pool, and the built-in host once it is off, keep no idle per-run
/// runner, though its run still waits. One a job names stays, busy or not.
#[tokio::test]
async fn a_draining_pool_removes_only_the_per_run_runners_no_job_was_given_to() -> Result<()> {
    for (why, drain) in [
        ("paused", "UPDATE runner_pools SET paused=1"),
        (
            "built-in host off",
            "INSERT OR REPLACE INTO settings (key,value,updated_at) VALUES ('builtinRunnerHostEnabled','false',1)",
        ),
    ] {
        let setup = setup(&format!("{}{}", pool("ci", 5, 9), waiting_run(100, 2, 5))).await?;
        let database = &setup.app.database;
        switch(database, true).await?;
        pass(&setup).await?;
        assert_eq!(registered(&setup), [Some(100), Some(100)], "{why}");
        let accepted = setup.github_registrations.accepted();
        sqlx::query("UPDATE workflow_jobs SET status='in_progress',runner_name=? WHERE id=1000")
            .bind(&accepted[0].name)
            .execute(database)
            .await?;
        later(database, PAST_GRACE).await?;
        sql(database, drain).await?;
        pass(&setup).await?;
        pass(&setup).await?;
        assert_removed(&setup, &accepted[1], why).await?;
        let kept = row(database, &accepted[0]).await?;
        assert!(
            !kept.deleted && kept.status != "failed",
            "{why}: the runner a job names was removed ({})",
            kept.status
        );
        assert_eq!(registered(&setup).len(), 2, "{why}: a runner was started");
        setup.finish().await?;
    }
    Ok(())
}

/// With the setting off, the clean-up does not run, but a per-run runner must
/// not hold its place for ever: it goes once it has been idle for the pool's
/// idle timeout and its run has no job waiting, even while another runner of
/// the pool works, which holds back the pool's own scale-down.
#[tokio::test]
async fn with_the_setting_off_an_idle_per_run_runner_goes_at_the_idle_timeout() -> Result<()> {
    let setup = setup(&format!(
        "{}{}{} UPDATE runner_pools SET idle_timeout_minutes=30 WHERE id='ci';",
        pool("ci", 5, 9),
        waiting_run(100, 1, 5),
        waiting_run(101, 1, 3),
    ))
    .await?;
    let database = &setup.app.database;
    switch(database, false).await?;
    pass(&setup).await?;
    assert_eq!(registered(&setup), [Some(100), Some(101)]);
    let accepted = setup.github_registrations.accepted();
    sql(
        database,
        &format!(
            "UPDATE runners SET busy=1,status='busy',current_job_id=1010 WHERE name='{name}';
             UPDATE workflow_jobs SET status='in_progress',runner_name='{name}' WHERE id=1010",
            name = accepted[1].name
        ),
    )
    .await?;
    cancel(database, 1000).await?;

    later(database, PAST_GRACE).await?;
    pass(&setup).await?;
    assert_eq!(
        in_service(&setup).await?,
        BTreeMap::from([(Some(100), 1), (Some(101), 1)]),
        "before the idle timeout"
    );
    later(database, 30).await?;
    pass(&setup).await?;
    assert_removed(&setup, &accepted[0], "after the idle timeout").await?;
    assert_eq!(in_service(&setup).await?, BTreeMap::from([(Some(101), 1)]));
    setup.finish().await
}

// ---------------------------------------------------------------------------
// On a fleet machine
// ---------------------------------------------------------------------------

/// [`Fleet::github_autoscaling`] with run 100 waiting for `jobs` runners.
async fn fleet(jobs: i64) -> Result<Fleet> {
    let fleet =
        Fleet::github_autoscaling(&format!("{REPOSITORIES}{}", waiting_run(100, jobs, 1))).await?;
    switch(&fleet.setup.app.database, true).await?;
    Ok(fleet)
}

/// Every placement of the pool, oldest first.
async fn placements(fleet: &Fleet) -> Result<Vec<gridops_core::fleet::PlacementId>> {
    let ids: Vec<String> =
        sqlx::query_scalar("SELECT id FROM workload_placements ORDER BY created_at,rowid")
            .fetch_all(&fleet.setup.app.database)
            .await?;
    ids.iter().map(|id| Ok(id.parse()?)).collect()
}

/// A machine's per-run runner is registered with its run's label only. It is
/// never removed while it connects, however long that takes and though its run
/// was cancelled long ago: the grace period starts when it has connected, not
/// when it was started.
#[tokio::test]
async fn a_fleet_runner_has_only_its_runs_label_and_is_not_removed_while_it_connects() -> Result<()>
{
    let fleet = fleet(1).await?;
    let database = &fleet.setup.app.database;
    let (runner, placement) = fleet.registered().await?;
    let accepted = fleet.setup.github_registrations.accepted();
    assert_eq!(accepted.len(), 1, "{accepted:?}");
    assert_eq!(
        sorted(&accepted[0].labels),
        exactly(["self-hosted", "linux", "x64"], &per_run(100))
    );
    assert!(accepted[0].name.starts_with("pool-gh-"));

    cancel(database, 1000).await?;
    later(database, PAST_GRACE).await?;
    fleet.pass().await?;
    let connecting = row(database, &accepted[0]).await?;
    assert_eq!(
        (connecting.status.as_str(), connecting.deleted),
        ("starting", false),
        "removed while it connected"
    );
    fleet.started(placement).await?;
    fleet.pass().await?;
    fleet.pass().await?;
    let connected = row(database, &accepted[0]).await?;
    assert_eq!(
        (connected.status.as_str(), connected.deleted),
        ("online", false),
        "removed the moment it had connected"
    );

    later(database, PAST_GRACE).await?;
    fleet.pass().await?;
    let gone = row(database, &accepted[0]).await?;
    assert_eq!((gone.id.as_str(), gone.deleted), (runner.as_str(), true));
    fleet.finish().await
}

/// The count is per run over every host: a machine's runner on the way counts
/// for its job when a pool on the built-in host takes the run over, which then
/// starts one for the next job only.
#[tokio::test]
async fn a_machines_runner_counts_for_the_run_on_the_built_in_host_too() -> Result<()> {
    let fleet = fleet(1).await?;
    let database = &fleet.setup.app.database;
    fleet.running().await?;
    sql(
        database,
        &format!(
            "{} UPDATE runner_pools SET choose_first=1,per_run_runners=1 WHERE id='ci';",
            pool("ci", 5, 9)
        ),
    )
    .await?;
    fleet.pass().await?;
    fleet.pass().await?;
    assert_eq!(
        registered(&fleet.setup),
        [Some(100)],
        "a second runner for the one job"
    );

    sql(database, &job(1001, 100, 1, &per_run(100))).await?;
    fleet.pass().await?;
    fleet.pass().await?;
    let pools: Vec<String> = sqlx::query_scalar(
        "SELECT pool_id FROM runners WHERE target_run_id=100 AND deleted_at IS NULL ORDER BY pool_id",
    )
    .fetch_all(database)
    .await?;
    assert_eq!(pools, ["ci", "pool-gh"]);
    fleet.finish().await
}

/// A machine that fails a per-run runner's start gets the run another runner,
/// again with its run's label only and for the same run.
#[tokio::test]
async fn a_failed_fleet_start_is_retried_for_the_same_run() -> Result<()> {
    let fleet = fleet(1).await?;
    let (first, placement) = fleet.registered().await?;
    fleet
        .failed(placement, "start_runner", FailureCode::Dependency, None)
        .await?;
    fleet.pass().await?;
    let (second, placement) = fleet.newest().await?;
    assert_ne!(second, first, "no replacement was placed");
    fleet.prepared(placement).await?;
    fleet.pass().await?;

    let accepted = fleet.setup.github_registrations.accepted();
    assert_eq!(accepted.len(), 2, "{accepted:?}");
    for registration in &accepted {
        assert_eq!(
            sorted(&registration.labels),
            exactly(["self-hosted", "linux", "x64"], &per_run(100))
        );
    }
    let retried: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM workload_intents WHERE workload_id=? AND retry_of_placement_id IS NOT NULL",
    )
    .bind(&second)
    .fetch_one(&fleet.setup.app.database)
    .await?;
    assert_eq!(retried, 1, "the replacement is the retry's");
    fleet.finish().await
}

/// No replacement is made for a run that doesn't need one: its last job was
/// cancelled, or its other runner on the way covers the job still waiting.
#[tokio::test]
async fn a_failed_fleet_start_is_not_retried_when_the_run_needs_no_other_runner() -> Result<()> {
    for jobs in [1, 2] {
        let fleet = fleet(jobs).await?;
        let database = &fleet.setup.app.database;
        // One at a time: a machine prepares no more until it has started one.
        for _ in 0..jobs {
            fleet.registered().await?;
        }
        let placed = placements(&fleet).await?;
        assert_eq!(i64::try_from(placed.len())?, jobs, "one runner per job");

        cancel(database, 1000).await?;
        fleet
            .failed(placed[0], "start_runner", FailureCode::Dependency, None)
            .await?;
        fleet.pass().await?;
        fleet.pass().await?;
        let runners: Vec<String> =
            sqlx::query_scalar("SELECT status FROM runners WHERE pool_id='pool-gh'")
                .fetch_all(database)
                .await?;
        assert_eq!(
            i64::try_from(runners.len())?,
            jobs,
            "a replacement was made: {runners:?}"
        );
        assert_eq!(
            runners
                .iter()
                .filter(|status| *status == "starting")
                .count(),
            placed.len() - 1,
            "the failed runner is still counted: {runners:?}"
        );
        fleet.finish().await?;
    }
    Ok(())
}

/// A per-run runner still waiting for a machine is withdrawn with its start
/// request when its run is cancelled, so a dead request takes no machine's
/// room later (#295). Nothing of it is registered or connecting.
#[tokio::test]
async fn a_cancelled_runs_queued_start_request_is_withdrawn() -> Result<()> {
    let fleet = fleet(1).await?;
    let database = &fleet.setup.app.database;
    // The machine is online and full, so the request can only wait.
    sql(database, "UPDATE host_resource_domains SET cpu_millis=0").await?;
    fleet.pass().await?;
    let requests = async || -> Result<Vec<(String, String)>> {
        Ok(sqlx::query_as(
            "SELECT i.status,r.status FROM workload_intents i JOIN runners r ON r.id=i.workload_id",
        )
        .fetch_all(database)
        .await?)
    };
    assert_eq!(
        requests().await?,
        [("queued".to_owned(), "starting".to_owned())],
        "one start request waits for a machine"
    );

    cancel(database, 1000).await?;
    later(database, PAST_GRACE).await?;
    fleet.pass().await?;
    fleet.pass().await?;
    let requests = requests().await?;
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert_eq!(requests[0].0, "cancelled");
    assert!(
        ["failed", "deleted"].contains(&requests[0].1.as_str()),
        "{requests:?}"
    );
    fleet.finish().await
}

/// Today's eviction of idle fleet runners for other queued work leaves
/// per-run runners to their own clean-up, and still takes a plain one.
#[tokio::test]
async fn an_idle_per_run_runner_is_not_evicted_for_other_work() -> Result<()> {
    let fleet = fleet(1).await?;
    let database = &fleet.setup.app.database;
    let (runner, _) = fleet.running().await?;
    assert_eq!(
        fleet.setup.github_registrations.accepted()[0].run(),
        Some(100)
    );
    // Another run waits for the machine, which the first runner fills.
    sql(database, "UPDATE host_resource_domains SET cpu_millis=1000").await?;
    sql(database, &waiting_run(101, 1, 1)).await?;
    fleet.pass().await?;
    later(database, PAST_GRACE).await?;
    let evicted = || idle_fleet_runner_to_evict(database, "pool-gh", now_millis());
    assert_eq!(evicted().await?, None);
    sqlx::query("UPDATE runners SET target_run_id=NULL WHERE id=?")
        .bind(&runner)
        .execute(database)
        .await?;
    assert_eq!(
        evicted().await?,
        Some(runner.clone()),
        "the same runner, plain"
    );

    // In its repository, a job only a run's own runner can take keeps no plain
    // one; a job it can take does.
    sql(
        database,
        "UPDATE runners SET target_repository_id=(SELECT repository_id FROM workflow_runs WHERE id=101)",
    )
    .await?;
    assert_eq!(evicted().await?, Some(runner), "only per-run jobs wait");
    sql(
        database,
        r#"UPDATE workflow_jobs SET labels='["self-hosted","linux"]' WHERE run_id=101"#,
    )
    .await?;
    assert_eq!(evicted().await?, None, "a job it can take waits");
    fleet.finish().await
}

// ---------------------------------------------------------------------------
// Query plans
// ---------------------------------------------------------------------------

/// The built-in host's insert and the eviction's read for the other CI platforms
/// search `runners` and `workflow_jobs` through an index. The one for GitHub's
/// runners is `idle_eviction_tests`'.
#[tokio::test]
async fn the_host_insert_and_the_eviction_scan_neither_runners_nor_workflow_jobs() -> Result<()> {
    let setup = setup("").await?;
    for (statement, tables) in [
        (INSERT_HOST_RUNNER, ["waiting_job", "coming"]),
        (IDLE_OTHER_FLEET_RUNNER, ["r", "job"]),
    ] {
        let plan: Vec<String> = sqlx::query(sqlx::AssertSqlSafe(format!(
            "EXPLAIN QUERY PLAN {statement}"
        )))
        .fetch_all(&setup.app.database)
        .await?
        .iter()
        .map(|row| row.get("detail"))
        .collect();
        for table in tables {
            assert!(
                plan.iter()
                    .any(|step| step.starts_with(&format!("SEARCH {table} ")))
                    && !plan
                        .iter()
                        .any(|step| format!("{step} ").starts_with(&format!("SCAN {table} "))),
                "{table}: {plan:#?}"
            );
        }
    }
    setup.finish().await
}
