//! A pool that is full records no autoscale request on every pass (#409),
//! whatever kinds of runner fill it and whatever its per-run setting says.
//!
//! Whole reconciler passes through the stand-in manager and GitHub of
//! `start_tests`, on the real database file. Every runner is busy, so none can
//! be removed, and the pool is at its maximum, so none can be started: three
//! plain jobs and three jobs of one run wait, and nothing can change.

use super::*;
use start_tests::{PASS_LIMIT, Setup};

const LABEL: &str = "self-hosted-linux-fast";
const PASSES: usize = 20;

async fn pass(setup: &Setup) -> Result<()> {
    tokio::time::timeout(PASS_LIMIT, run_pass(&setup.app)).await?;
    Ok(())
}

/// Pool `ci` for [`LABEL`] on the built-in host, whose stored count is
/// `desired`, between none and `max`, with the per-run setting `per_run`.
fn pool(desired: i64, max: i64, per_run: bool) -> String {
    format!(
        r#"INSERT INTO runner_pools (id,installation_id,name,scope,image,provider,providers,labels,docker_image,tart_image,desired_count,min_count,max_count,idle_timeout_minutes,autoscaling_enabled,per_run_runners,created_at,updated_at)
             VALUES ('ci',1,'ci','organization','runner:latest','docker','["docker"]','["{LABEL}","shared"]','runner:latest','',{desired},0,{max},1440,1,{},9,9);"#,
        i64::from(per_run)
    )
}

/// `plain` busy plain runners and `for_runs` busy runners of run 300.
fn busy_runners(plain: usize, for_runs: usize) -> String {
    let plain = (0..plain).map(|index| {
        format!(
            "INSERT INTO runners (id,pool_id,name,status,busy,created_at,updated_at) VALUES ('plain-{index}','ci','plain-{index}','busy',1,1,1);"
        )
    });
    let for_runs = (0..for_runs).map(|index| {
        format!(
            "INSERT INTO runners (id,pool_id,name,status,busy,created_at,updated_at,target_run_id,target_run_label)
               VALUES ('run-{index}','ci','run-{index}','busy',1,1,1,300,'{LABEL}--run-300');"
        )
    });
    plain.chain(for_runs).collect()
}

/// Run 300, whose jobs the busy runners hold; run 200 with three plain jobs
/// and run 100 with three jobs of its own label, all waiting.
fn queue() -> String {
    let now = now_millis();
    let waiting = now - 5 * 60_000;
    let run = |id: i64, status: &str| {
        format!(
            "INSERT INTO workflow_runs (id,repository_id,workflow_name,run_number,event,status,head_branch,head_sha,html_url,github_created_at,github_updated_at,created_at,updated_at)
               VALUES ({id},10,'CI',1,'pull_request','{status}','topic','abc','https://github.com/octo-org/app/actions/runs/{id}',{waiting},{waiting},{waiting},{waiting});"
        )
    };
    let job = |id: i64, run: i64, label: String| {
        format!(
            r#"INSERT INTO workflow_jobs (id,run_id,name,status,labels,html_url,created_at,updated_at)
                 VALUES ({id},{run},'job-{id}','queued','["{label}"]','https://github.com/octo-org/app/actions/runs/{run}/job/{id}',{waiting},{waiting});"#
        )
    };
    let plain = (0..3).map(|index| job(2000 + index, 200, LABEL.to_owned()));
    let per_run = (0..3).map(|index| job(1000 + index, 100, format!("{LABEL}--run-100")));
    [
        run(300, "in_progress"),
        run(200, "queued"),
        run(100, "queued"),
    ]
    .into_iter()
    .chain(plain)
    .chain(per_run)
    .collect()
}

async fn setup(extra: &str) -> Result<Setup> {
    Setup::new(
        &format!(
            "UPDATE runner_pools SET desired_count=0 WHERE id IN ('pool-mac','pool-linux');
             INSERT INTO repositories (id,installation_id,owner,name,full_name,private,default_branch,html_url,last_synced_at,created_at,updated_at)
               VALUES (10,1,'octo-org','app','octo-org/app',0,'main','https://github.com/octo-org/app',1,1,1);
             {extra}"
        ),
        tart_lane::SLOT_WATCH_INTERVAL,
    )
    .await
}

/// The events and audit rows that say the count was raised.
async fn autoscale_records(database: &SqlitePool) -> Result<(i64, i64)> {
    Ok(sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM audit_events WHERE action='runner_pool.autoscaled'),
                (SELECT COUNT(*) FROM runner_events WHERE event='Autoscale requested')",
    )
    .fetch_one(database)
    .await?)
}

/// A full pool of busy runners with plain and per-run jobs waiting changes
/// nothing, so each pass records nothing: the setting on or off, plain
/// runners, runners of a run or both.
#[tokio::test]
async fn a_full_pool_of_busy_runners_records_no_autoscale_in_twenty_passes() -> Result<()> {
    for (what, per_run, plain, for_runs) in [
        ("on, plain and per-run runners", true, 2, 2),
        ("on, per-run runners only", true, 0, 4),
        ("off, plain and per-run runners", false, 2, 2),
        ("on, plain runners only", true, 4, 0),
    ] {
        let setup = setup(&format!(
            "{}{}{}",
            pool(4, 4, per_run),
            busy_runners(plain, for_runs),
            queue()
        ))
        .await?;
        let database = &setup.app.database;
        for round in 1..=PASSES {
            pass(&setup).await?;
            assert_eq!(
                autoscale_records(database).await?,
                (0, 0),
                "setting {what}: audits and events after pass {round}"
            );
        }
        let (stored, in_service): (i64, i64) = sqlx::query_as(
            "SELECT (SELECT desired_count FROM runner_pools WHERE id='ci'),
                    (SELECT COUNT(*) FROM runners WHERE pool_id='ci' AND deleted_at IS NULL)",
        )
        .fetch_one(database)
        .await?;
        assert_eq!((stored, in_service), (4, 4), "setting {what}: a full pool");
        setup.finish().await?;
    }
    Ok(())
}

/// A genuine rise of the count is still recorded, once: the pool has room, so
/// the first pass raises it, and no later pass raises it again.
#[tokio::test]
async fn a_genuine_rise_of_the_count_is_recorded_once() -> Result<()> {
    for (what, per_run, plain, for_runs) in [
        ("on, plain and per-run runners", true, 2, 2),
        ("off, plain runners only", false, 4, 0),
    ] {
        let setup = setup(&format!(
            "{}{}{}",
            pool(4, 6, per_run),
            busy_runners(plain, for_runs),
            queue()
        ))
        .await?;
        let database = &setup.app.database;
        for round in 1..=PASSES {
            pass(&setup).await?;
            let records = autoscale_records(database).await?;
            assert!(
                records == (1, 1),
                "setting {what}: audits and events after pass {round}: {records:?}"
            );
        }
        setup.finish().await?;
    }
    Ok(())
}
