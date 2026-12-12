//! #316: a pool with no machine that can take new work passes its queued
//! jobs on.
//!
//! A queued job goes to the first compatible pool with room. On 2026-12-10
//! `linux-host-i`, pinned to host-i, had no busy runner, so it had room and claimed
//! every `self-hosted-linux` job, while host-i took no new work because a
//! placement on it was uncertain. `linux` never scaled for those jobs. Now a
//! pool counts as having room for a job only when some machine of a platform
//! that can run the job is eligible for new work, by the same rule
//! admission uses (its profile's machine pin included); a pool's built-in
//! host always is. Every view of the queue (the scaler's demand, the
//! ownership the Overview shows, GitHub's and GitLab's) changes together.

use anyhow::{Context as _, Result};
use gridops_core::{
    assigned_queued_jobs, autoscaling::waiting_gitlab_jobs, connect_database_path, now_millis,
    queued_job_ownership, waiting_job_ownership,
};
use sqlx::SqlitePool;

const HOST_I: &str = "31600000-0000-4000-8000-000000000001";
const HOST_E: &str = "31600000-0000-4000-8000-000000000002";
const MAC: &str = "31600000-0000-4000-8000-000000000003";
/// Pool `linux-host-i`'s Linux platform, pinned to host-i.
const PINNED_PROFILE: &str = "31600000-0000-4000-8000-0000000000a1";
const UNCERTAIN: &str = "31600000-0000-4000-8000-0000000000c1";

struct Queue {
    db: SqlitePool,
    /// Removed on drop, after everything that uses it.
    directory: tempfile::TempDir,
}

/// An approved, active machine that is online, with work authority and a
/// ready, enabled backend of `runtime`/`os`/`arch`, granted both targets.
fn machine(id: &str, name: &str, runtime: &str, os: &str, arch: &str) -> String {
    let now = now_millis();
    format!(
        "INSERT INTO fleet_hosts (id,name,host_os,architecture,enrollment_state,lifecycle_state,integrity_state,
           agent_session_id,boot_id,authority_incarnation,last_heartbeat_at,last_inventory_at,authority_expires_at,
           inventory_complete,inventory_epoch,inventory_session_id,inventory_boot_id,pressure_state,created_at,updated_at)
         VALUES ('{id}','{name}','{os}','{arch}','approved','active','verified',
           '{id}','boot','incarnation',{now},{now},{expires},1,1,'{id}','boot','normal',1,1);
         INSERT INTO host_resource_domains (id,host_id,parent_domain_id,name,cpu_millis,memory_mib,disk_bytes)
           VALUES ('{id}-root','{id}',NULL,'Physical',16000,32768,107374182400);
         INSERT INTO host_backends (id,host_id,domain_id,runtime_kind,execution_os,architecture,readiness,enabled,created_at,updated_at)
           VALUES ('{id}-backend','{id}','{id}-root','{runtime}','{os}','{arch}','ready',1,1,1);
         INSERT INTO host_target_grants (host_id,target_id,allow_schedule,revision)
           VALUES ('{id}','target-gh',1,1),('{id}','target-gl',1,1);",
        expires = now + 90_000,
    )
}

/// A fleet platform of `pool`, placed on machines only, for `target`.
fn platform(id: &str, pool: &str, runtime: &str, os: &str, arch: &str, target: &str) -> String {
    format!(
        "INSERT INTO pool_execution_profiles (id,pool_id,name,enabled,runtime_kind,execution_os,architecture,mode,
           all_authorized_hosts,image,cpu_millis,memory_mib,disk_bytes,placement,created_at,updated_at)
         VALUES ('{id}','{pool}','{os}-{arch}',1,'{runtime}','{os}','{arch}','ephemeral',1,'runner:fixture',
           1000,1024,0,'machines',1,1);
         INSERT INTO profile_ci_targets (profile_id,target_id) VALUES ('{id}','{target}');"
    )
}

impl Queue {
    /// Installation 1, repository 10 with its open run 20, GitLab connection
    /// `conn-a`, and their fleet targets; host-i and host-e (Linux x64 Docker)
    /// and a Mac (macOS arm64 Tart); then `extra`.
    async fn new(extra: &str) -> Result<Self> {
        let directory = tempfile::Builder::new()
            .prefix("gridops-316-queue-")
            .tempdir()?;
        let db = connect_database_path(&directory.path().join("gridops.sqlite")).await?;
        let mut sql = String::from(
            r#"
            INSERT INTO installations (id,account_id,account_login,account_type,target_type,repository_selection,created_at,updated_at)
              VALUES (1,1,'octo-org','Organization','Organization','all',1,1);
            INSERT INTO repositories (id,installation_id,owner,name,full_name,private,default_branch,html_url,last_synced_at,created_at,updated_at)
              VALUES (10,1,'octo-org','gridops','octo-org/gridops',0,'master','https://github.com/octo-org/gridops',1,1,1);
            INSERT INTO workflow_runs (id,repository_id,workflow_name,run_number,event,status,head_sha,html_url,github_created_at,github_updated_at,created_at,updated_at)
              VALUES (20,10,'CI',1,'push','queued','abc123','https://github.com/octo-org/gridops/actions/runs/20',1,1,1,1);
            INSERT INTO gitlab_connections (id,name,base_url,scope_kind,scope_id,scope_path,access_token_key,webhook_secret_key,created_at,updated_at)
              VALUES ('conn-a','a','https://gitlab-a.example.test','project',11,'group/a','gitlab.conn-a.token','gitlab.conn-a.webhook',1,1);
            INSERT INTO fleet_ci_targets (id,kind,canonical_key,installation_id,repository_id)
              VALUES ('target-gh','github_repository','github:1:10',1,10);
            INSERT INTO fleet_ci_targets (id,kind,canonical_key,gitlab_connection_id,gitlab_project_id)
              VALUES ('target-gl','gitlab_project','gitlab:conn-a:project:11','conn-a',11);
            "#,
        );
        for (id, name, runtime, os, arch) in [
            (HOST_I, "host-i", "docker", "linux", "x64"),
            (HOST_E, "host-e", "docker", "linux", "x64"),
            (MAC, "mac", "tart_vm", "macos", "arm64"),
        ] {
            sql.push_str(&machine(id, name, runtime, os, arch));
        }
        sql.push_str(extra);
        sqlx::raw_sql(sqlx::AssertSqlSafe(sql)).execute(&db).await?;
        Ok(Self { db, directory })
    }

    /// An uncertain placement of `linux-host-i` for `target` on host-i: the cleanup
    /// of a runner that was cut short.
    async fn uncertain_on_host_i(&self, target: &str) -> Result<()> {
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "INSERT INTO fleet_operations (id,kind,principal_kind,principal_scope,idempotency_key,request_hash,status,created_at,updated_at)
               VALUES ('{UNCERTAIN}','submit_workload','autoscaler','autoscaler:test','{UNCERTAIN}','test','succeeded',1,1);
             INSERT INTO workload_intents (id,workload_id,generation,kind,pool_id,profile_id,target_id,expected_profile_revision,status,created_at,updated_at)
               VALUES ('{UNCERTAIN}','{UNCERTAIN}',1,'ci_runner','linux-host-i','{PINNED_PROFILE}','{target}',1,'admitted',1,1);
             INSERT INTO workload_placements (id,intent_id,workload_id,generation,host_id,backend_id,host_epoch,profile_revision,target_id,config_snapshot_json,cpu_millis,memory_mib,disk_bytes,state,created_at,updated_at)
               VALUES ('{UNCERTAIN}','{UNCERTAIN}','{UNCERTAIN}',1,'{HOST_I}','{HOST_I}-backend',1,1,'{target}','{{}}',1000,1024,0,'uncertain',1,1);"
        )))
        .execute(&self.db)
        .await?;
        Ok(())
    }

    /// The agent's cleanup proved the runner gone: the placement settles.
    async fn settle(&self) -> Result<()> {
        let now = now_millis();
        sqlx::query(
            "UPDATE workload_placements
                SET state='cleaned',local_absence_proven_at=?,delayed_starts_excluded_at=?,updated_at=?
              WHERE id=?",
        )
        .bind(now)
        .bind(now)
        .bind(now)
        .bind(UNCERTAIN)
        .execute(&self.db)
        .await?;
        Ok(())
    }

    async fn github_job(&self, id: i64, labels: &str, created_at: i64) -> Result<()> {
        sqlx::query(
            "INSERT INTO workflow_jobs (id,run_id,name,status,labels,html_url,created_at,updated_at)
             VALUES (?,20,?,'queued',?,'https://github.com/octo-org/gridops/actions/runs/20',?,?)",
        )
        .bind(id)
        .bind(format!("job-{id}"))
        .bind(labels)
        .bind(created_at)
        .bind(created_at)
        .execute(&self.db)
        .await?;
        Ok(())
    }

    async fn gitlab_job(&self, job_id: i64, created_at: i64) -> Result<()> {
        sqlx::query(
            "INSERT INTO gitlab_jobs (id,connection_id,project_id,job_id,pipeline_id,status,tag_list,status_changed_at,created_at,updated_at)
             VALUES (?,'conn-a',11,?,1,'pending','[\"docker\"]',?,?,?)",
        )
        .bind(uuid::Uuid::new_v4().to_string())
        .bind(job_id)
        .bind(created_at)
        .bind(created_at)
        .bind(created_at)
        .execute(&self.db)
        .await?;
        Ok(())
    }

    /// The scaler's owner of each queued GitHub job, by job id.
    async fn scaler_owners(&self) -> Result<Vec<(i64, String)>> {
        Ok(queued_job_ownership(&self.db)
            .await?
            .into_iter()
            .map(|owner| (owner.job_id, owner.pool_id))
            .collect())
    }

    /// The pool each waiting GitHub job is shown under, by job id.
    async fn shown_owners(&self) -> Result<Vec<(i64, String)>> {
        Ok(waiting_job_ownership(&self.db)
            .await?
            .into_iter()
            .map(|owner| (owner.job_id, owner.pool_id))
            .collect())
    }

    /// The pool each waiting GitLab job is shown under, by job id.
    async fn shown_gitlab_owners(&self) -> Result<Vec<(i64, Option<String>)>> {
        Ok(waiting_gitlab_jobs(&self.db)
            .await?
            .into_iter()
            .map(|job| (job.job_id, job.owner.map(|owner| owner.pool_id)))
            .collect())
    }

    /// The queued jobs the scaler sizes each pool for: `linux-host-i`'s, then
    /// `linux`'s.
    async fn demand(&self) -> Result<(i64, i64)> {
        Ok((
            assigned_queued_jobs(&self.db, "linux-host-i").await?,
            assigned_queued_jobs(&self.db, "linux").await?,
        ))
    }

    async fn close(self) -> Result<()> {
        self.db.close().await;
        self.directory.close().context("removing the test database")
    }
}

/// `linux-host-i`'s Linux platform runs on host-i only.
fn pinned_to_host_i() -> String {
    format!(
        "INSERT INTO profile_host_selectors (profile_id,kind,host_id) VALUES ('{PINNED_PROFILE}','host','{HOST_I}');"
    )
}

/// `linux-host-i` (pinned to host-i) and `linux` (any machine), both organization
/// pools of installation 1 with room for five runners, running GitHub jobs
/// labelled `self-hosted`; `linux-host-i` is the older, so it is chosen first.
fn github_pools() -> String {
    let mut sql = String::from(
        "INSERT INTO runner_pools (id,installation_id,name,scope,labels,image,max_count,autoscaling_enabled,created_at,updated_at)
           VALUES ('linux-host-i',1,'linux-host-i','organization','[\"self-hosted\"]','runner:fixture',5,1,1,1),
                  ('linux',1,'linux','organization','[\"self-hosted\"]','runner:fixture',5,1,2,2);",
    );
    sql.push_str(&platform(
        PINNED_PROFILE,
        "linux-host-i",
        "docker",
        "linux",
        "x64",
        "target-gh",
    ));
    sql.push_str(&pinned_to_host_i());
    sql.push_str(&platform(
        "31600000-0000-4000-8000-0000000000b1",
        "linux",
        "docker",
        "linux",
        "x64",
        "target-gh",
    ));
    sql
}

/// The incident: a queued Linux job passes over `linux-host-i`, whose only
/// machine (host-i, by its pin) holds an uncertain placement, although host-e
/// could run `linux-host-i`'s platform but for the pin. `linux` owns it, in the
/// scaler's view and in the one shown, and scales for it. Once host-i settles,
/// `linux-host-i` owns its jobs again (brief AC4 and AC5, GitHub).
#[tokio::test]
async fn a_github_job_passes_over_a_pool_whose_pinned_machine_takes_no_new_work() -> Result<()> {
    let queue = Queue::new(&github_pools()).await?;
    queue.uncertain_on_host_i("target-gh").await?;
    let now = now_millis();
    queue
        .github_job(100, r#"["self-hosted","linux"]"#, now - 60_000)
        .await?;

    assert_eq!(queue.scaler_owners().await?, [(100, "linux".to_owned())]);
    assert_eq!(queue.shown_owners().await?, [(100, "linux".to_owned())]);
    assert_eq!(queue.demand().await?, (0, 1), "linux scales for the job");

    queue.settle().await?;
    queue
        .github_job(101, r#"["self-hosted","linux"]"#, now)
        .await?;
    let owners = vec![
        (100, "linux-host-i".to_owned()),
        (101, "linux-host-i".to_owned()),
    ];
    assert_eq!(queue.scaler_owners().await?, owners);
    assert_eq!(queue.shown_owners().await?, owners);
    assert_eq!(queue.demand().await?, (2, 0));
    queue.close().await
}

/// The same for a pending GitLab job, with `linux-host-i` marked "Choose
/// first" rather than older (brief AC4 and AC5, GitLab).
#[tokio::test]
async fn a_gitlab_job_passes_over_a_choose_first_pool_whose_pinned_machine_takes_no_new_work()
-> Result<()> {
    let mut sql = String::from(
        "INSERT INTO runner_pools (id,installation_id,name,scope,labels,image,max_count,autoscaling_enabled,choose_first,created_at,updated_at)
           VALUES ('linux',1,'linux','repository','[\"docker\"]','runner:fixture',5,1,0,1,1),
                  ('linux-host-i',1,'linux-host-i','repository','[\"docker\"]','runner:fixture',5,1,1,2,2);
         INSERT INTO runner_pool_gitlab_connections (pool_id,connection_id,created_at)
           VALUES ('linux','conn-a',1),('linux-host-i','conn-a',1);",
    );
    sql.push_str(&platform(
        PINNED_PROFILE,
        "linux-host-i",
        "docker",
        "linux",
        "x64",
        "target-gl",
    ));
    sql.push_str(&pinned_to_host_i());
    sql.push_str(&platform(
        "31600000-0000-4000-8000-0000000000b1",
        "linux",
        "docker",
        "linux",
        "x64",
        "target-gl",
    ));
    let queue = Queue::new(&sql).await?;
    queue.uncertain_on_host_i("target-gl").await?;
    let now = now_millis();
    queue.gitlab_job(500, now - 60_000).await?;

    assert_eq!(
        queue.shown_gitlab_owners().await?,
        [(500, Some("linux".to_owned()))]
    );
    assert_eq!(queue.demand().await?, (0, 1), "linux scales for the job");

    queue.settle().await?;
    queue.gitlab_job(501, now).await?;
    assert_eq!(
        queue.shown_gitlab_owners().await?,
        [
            (500, Some("linux-host-i".to_owned())),
            (501, Some("linux-host-i".to_owned()))
        ]
    );
    assert_eq!(queue.demand().await?, (2, 0));
    queue.close().await
}

/// Eligibility is per platform (handoff-A ruling 12): `linux-host-i` also runs
/// macOS on an eligible Mac, which does not make it a home for a Linux job
/// its Linux machine can't take. A macOS job, which only it runs, stays
/// with it.
#[tokio::test]
async fn a_pool_keeps_the_jobs_of_its_eligible_platform_and_passes_on_the_others() -> Result<()> {
    let mut sql = github_pools();
    sql.push_str(&platform(
        "31600000-0000-4000-8000-0000000000a2",
        "linux-host-i",
        "tart_vm",
        "macos",
        "arm64",
        "target-gh",
    ));
    let queue = Queue::new(&sql).await?;
    queue.uncertain_on_host_i("target-gh").await?;
    let now = now_millis();
    queue
        .github_job(100, r#"["self-hosted","linux"]"#, now - 60_000)
        .await?;
    queue
        .github_job(102, r#"["self-hosted","macos"]"#, now)
        .await?;

    let owners = vec![(100, "linux".to_owned()), (102, "linux-host-i".to_owned())];
    assert_eq!(queue.scaler_owners().await?, owners);
    assert_eq!(queue.shown_owners().await?, owners);
    assert_eq!(queue.demand().await?, (1, 1));
    queue.close().await
}
