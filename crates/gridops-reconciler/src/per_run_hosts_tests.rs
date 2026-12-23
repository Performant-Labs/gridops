//! Runners registered for one workflow run (#409) on several machines: the
//! count of a run's runners has no machine in it, so two machines starting
//! runners for one run share it.
//!
//! Through whole reconciler passes and the fleet machine of
//! `gitlab_lifecycle_tests::Fleet`, with a second machine added, on the real
//! database file.

use super::*;
use gitlab_lifecycle_tests::{Fleet, HOST};

const LABEL: &str = "self-hosted-linux-fast";
const SECOND_HOST: &str = "b1000000-0000-4000-8000-000000000002";

/// Run 100 with `jobs` jobs waiting for its own label, in repository 10.
#[allow(clippy::format_collect)]
fn waiting_run(jobs: i64) -> String {
    let queued = now_millis() - 60_000;
    let jobs = (0..jobs)
        .map(|index| {
            format!(
                r#"INSERT INTO workflow_jobs (id,run_id,name,status,labels,html_url,created_at,updated_at)
                     VALUES ({id},100,'job-{id}','queued','["{LABEL}--run-100"]','https://github.com/octo-org/app/actions/runs/100/job/{id}',{queued},{queued});"#,
                id = 1000 + index
            )
        })
        .collect::<String>();
    format!(
        r"INSERT INTO repositories (id,installation_id,owner,name,full_name,private,default_branch,html_url,last_synced_at,created_at,updated_at)
            VALUES (10,1,'octo-org','app','octo-org/app',0,'main','https://github.com/octo-org/app',1,1,1);
          INSERT INTO workflow_runs (id,repository_id,workflow_name,run_number,event,status,head_branch,head_sha,html_url,github_created_at,github_updated_at,created_at,updated_at)
            VALUES (100,10,'CI',1,'pull_request','in_progress','topic','abc','https://github.com/octo-org/app/actions/runs/100',{queued},{queued},{queued},{queued});
          {jobs}"
    )
}

/// A second machine like the first, authorised for the same targets. Each
/// machine has room for two runners, so three of them need both.
async fn add_a_machine(database: &SqlitePool) -> Result<()> {
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "UPDATE host_resource_domains SET cpu_millis=2000;
         INSERT INTO fleet_hosts (id,name,host_os,architecture,enrollment_state,lifecycle_state,integrity_state,epoch,
             boot_id,agent_session_id,authority_incarnation,last_heartbeat_at,last_inventory_at,authority_expires_at,
             inventory_complete,inventory_epoch,inventory_session_id,inventory_boot_id,pressure_state,created_at,updated_at)
           SELECT '{SECOND_HOST}','second-machine',host_os,architecture,enrollment_state,lifecycle_state,integrity_state,epoch,
             boot_id,agent_session_id,authority_incarnation,last_heartbeat_at,last_inventory_at,authority_expires_at,
             inventory_complete,inventory_epoch,inventory_session_id,inventory_boot_id,pressure_state,created_at,updated_at
             FROM fleet_hosts WHERE id='{HOST}';
         INSERT INTO host_resource_domains (id,host_id,parent_domain_id,name,cpu_millis,memory_mib,disk_bytes)
           SELECT 'b2000000-0000-4000-8000-000000000002','{SECOND_HOST}',NULL,name,cpu_millis,memory_mib,disk_bytes
             FROM host_resource_domains WHERE host_id='{HOST}';
         INSERT INTO host_backends (id,host_id,domain_id,runtime_kind,execution_os,architecture,readiness,enabled,
             capabilities_json,last_probed_at,probe_epoch,probe_session_id,probe_boot_id,probe_incarnation,created_at,updated_at)
           SELECT 'b3000000-0000-4000-8000-000000000002','{SECOND_HOST}','b2000000-0000-4000-8000-000000000002',runtime_kind,
             execution_os,architecture,readiness,enabled,capabilities_json,last_probed_at,probe_epoch,probe_session_id,
             probe_boot_id,probe_incarnation,created_at,updated_at
             FROM host_backends WHERE host_id='{HOST}';
         INSERT INTO host_target_grants (host_id,target_id,allow_schedule,allow_docker_socket,revision)
           SELECT '{SECOND_HOST}',target_id,allow_schedule,allow_docker_socket,revision
             FROM host_target_grants WHERE host_id='{HOST}';"
    )))
    .execute(database)
    .await?;
    Ok(())
}

/// A run with three jobs waiting, whose runners the pool starts on two
/// machines, ends with three runners: one for each job, whichever machine
/// started it, and none more however many passes follow.
#[tokio::test]
async fn a_runs_runners_on_two_machines_are_one_per_waiting_job() -> Result<()> {
    let fleet = Fleet::github_autoscaling(&waiting_run(3)).await?;
    let database = &fleet.setup.app.database;
    sqlx::raw_sql("UPDATE runner_pools SET per_run_runners=1")
        .execute(database)
        .await?;
    add_a_machine(database).await?;

    let runners = async || -> Result<i64> {
        Ok(sqlx::query_scalar(
            "SELECT COUNT(*) FROM runners WHERE pool_id='pool-gh' AND target_run_id=100 AND deleted_at IS NULL",
        )
        .fetch_one(database)
        .await?)
    };
    // The first machine prepares and starts what it is asked to, one request
    // at a time, as its agent does. The second is asked and answers nothing:
    // what it was asked is a runner on the way.
    for pass in 1..=12 {
        // As its agent does, the second machine keeps its heartbeat, authority
        // and probe current (the first is kept by the pass).
        let now = now_millis();
        sqlx::query(
            "UPDATE fleet_hosts SET last_heartbeat_at=?1,last_inventory_at=?1,authority_expires_at=?1+90000 WHERE id=?2",
        )
        .bind(now)
        .bind(SECOND_HOST)
        .execute(database)
        .await?;
        sqlx::query("UPDATE host_backends SET last_probed_at=? WHERE host_id=?")
            .bind(now)
            .bind(SECOND_HOST)
            .execute(database)
            .await?;
        fleet.pass().await?;
        let asked: Vec<(String, String)> = sqlx::query_as(
            "SELECT id,state FROM workload_placements WHERE host_id=? AND state IN ('preparing','starting')",
        )
        .bind(HOST)
        .fetch_all(database)
        .await?;
        for (placement, state) in asked {
            let placement = placement.parse()?;
            if state == "preparing" {
                fleet.prepared(placement).await?;
            } else {
                fleet.started(placement).await?;
            }
        }
        assert!(
            runners().await? <= 3,
            "pass {pass}: more runners than the run has waiting jobs"
        );
    }
    assert_eq!(runners().await?, 3, "a waiting job got no runner");
    let hosts: Vec<String> =
        sqlx::query_scalar("SELECT DISTINCT host_id FROM workload_placements ORDER BY host_id")
            .fetch_all(database)
            .await?;
    assert_eq!(
        hosts,
        [HOST, SECOND_HOST],
        "the runners did not use two machines"
    );
    let labels: Vec<String> =
        sqlx::query_scalar("SELECT DISTINCT target_run_label FROM runners WHERE pool_id='pool-gh'")
            .fetch_all(database)
            .await?;
    assert_eq!(labels, [format!("{LABEL}--run-100")]);
    fleet.finish().await
}
