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

use std::fmt::Write as _;

use anyhow::{Context as _, Result};
use gridops_core::{
    assigned_queued_jobs, autoscaling::waiting_gitlab_jobs, connect_database_path,
    fleet::targets::pools_over_their_machines, now_millis, queued_job_ownership,
    waiting_job_ownership,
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

/// A pool's machine budgets as its room (#400): `linux-host-i` ("Choose first") is
/// pinned, `linux` ("Choose last") runs anywhere, with the same labels. A machine's
/// budget is 16 CPUs; `linux-host-i` reserves 4 each, so a machine holds four of its
/// runners, below its maximum of 20.
fn overflow_pools() -> String {
    format!(
        "{}
         UPDATE runner_pools SET choose_first=1,max_count=20 WHERE id='linux-host-i';
         UPDATE runner_pools SET choose_last=1,max_count=20 WHERE id='linux';
         UPDATE pool_execution_profiles SET cpu_millis=4000 WHERE id='{PINNED_PROFILE}';",
        github_pools()
    )
}

impl Queue {
    /// Runner `number` of `linux-host-i`, placed on `host` with its room held, on a
    /// job or not, for run `run` or plain.
    async fn placed(&self, number: u8, host: &str, busy: bool, run: Option<i64>) -> Result<()> {
        let id = format!("40000000-0000-4000-8000-0000000000{number:02x}");
        let status = if busy { "busy" } else { "online" };
        let run = run.map_or("NULL,NULL".to_owned(), |run| {
            format!("{run},'shared--run-{run}'")
        });
        self.sql(&format!(
            "INSERT INTO runners (id,pool_id,target_repository_id,name,status,busy,target_run_id,target_run_label,created_at,updated_at)
               VALUES ('{id}','linux-host-i',10,'{id}','{status}',{busy},{run},1,1);
             INSERT INTO fleet_operations (id,kind,principal_kind,principal_scope,idempotency_key,request_hash,status,created_at,updated_at)
               VALUES ('{id}','submit_workload','autoscaler','autoscaler:test','{id}','test','succeeded',1,1);
             INSERT INTO workload_intents (id,workload_id,generation,kind,pool_id,profile_id,target_id,expected_profile_revision,status,created_at,updated_at)
               VALUES ('{id}','{id}',1,'ci_runner','linux-host-i','{PINNED_PROFILE}','target-gh',1,'admitted',1,1);
             INSERT INTO workload_placements (id,intent_id,workload_id,generation,host_id,backend_id,host_epoch,profile_revision,target_id,config_snapshot_json,cpu_millis,memory_mib,disk_bytes,state,created_at,updated_at)
               VALUES ('{id}','{id}','{id}',1,'{host}','{host}-backend',1,1,'target-gh','{{}}',4000,1024,0,'running',1,1);
             INSERT INTO capacity_allocations (id,placement_id,host_id,backend_id,host_epoch,domain_id,policy_revision,cpu_millis,memory_mib,disk_bytes,state,created_at,updated_at)
               VALUES ('{id}','{id}','{host}','{host}-backend',1,'{host}-root',1,4000,1024,0,'committed',1,1);",
        ))
        .await
    }

    /// A start request of `linux-host-i` that still waits for a machine.
    async fn waiting_start(&self, number: u8) -> Result<()> {
        let id = format!("40000000-0000-4000-8000-0000000000{number:02x}");
        self.sql(&format!(
            "INSERT INTO runners (id,pool_id,target_repository_id,name,status,created_at,updated_at)
               VALUES ('{id}','linux-host-i',10,'{id}','starting',1,1);
             INSERT INTO fleet_operations (id,kind,principal_kind,principal_scope,idempotency_key,request_hash,status,created_at,updated_at)
               VALUES ('{id}','submit_workload','autoscaler','autoscaler:test','{id}','test','queued',1,1);
             INSERT INTO workload_intents (id,workload_id,generation,kind,pool_id,profile_id,target_id,expected_profile_revision,status,created_at,updated_at)
               VALUES ('{id}','{id}',1,'ci_runner','linux-host-i','{PINNED_PROFILE}','target-gh',1,'queued',1,1);"
        ))
        .await
    }

    async fn sql(&self, sql: &str) -> Result<()> {
        sqlx::raw_sql(sqlx::AssertSqlSafe(sql.to_owned()))
            .execute(&self.db)
            .await?;
        Ok(())
    }

    /// Pools that start runners for one run, and a second run (21) besides run 20.
    async fn two_runs(&self) -> Result<()> {
        self.sql(
            "UPDATE runner_pools SET labels='[\"shared\"]',per_run_runners=1;
             INSERT INTO workflow_runs (id,repository_id,workflow_name,run_number,event,status,head_sha,html_url,github_created_at,github_updated_at,created_at,updated_at)
               SELECT 21,repository_id,workflow_name,run_number+1,event,status,head_sha,html_url,github_created_at,github_updated_at,created_at,updated_at
                 FROM workflow_runs WHERE id=20;",
        )
        .await
    }

    /// Queued job `id`, younger the higher its id, that asks for a runner of `run`, or for
    /// a plain one.
    async fn job_of(&self, id: i64, run: Option<i64>) -> Result<()> {
        let labels = run.map_or(r#"["shared"]"#.to_owned(), |run| {
            format!(r#"["shared--run-{run}"]"#)
        });
        self.github_job(id, &labels, now_millis() - 60_000 + id)
            .await?;
        self.sql(&format!(
            "UPDATE workflow_jobs SET run_id={} WHERE id={id};",
            run.unwrap_or(20)
        ))
        .await
    }

    /// `count` queued Linux jobs, oldest first, from id 100.
    async fn linux_jobs(&self, count: i64) -> Result<()> {
        let start = now_millis() - 60_000;
        for index in 0..count {
            self.github_job(100 + index, r#"["self-hosted","linux"]"#, start + index)
                .await?;
        }
        Ok(())
    }
}

/// #400, the acceptance test: with as many busy runners as its machine's budget
/// holds, a pinned pool below its maximum has no room, and the next job is the
/// "Choose last" pool's.
#[tokio::test]
async fn a_pinned_pool_whose_machine_is_full_passes_its_next_job_on() -> Result<()> {
    let queue = Queue::new(&overflow_pools()).await?;
    for number in 0..3 {
        queue.placed(number, HOST_I, true, None).await?;
    }
    queue.linux_jobs(2).await?;
    // Room for a fourth runner: the older job only.
    assert_eq!(queue.demand().await?, (1, 1));
    let shared = vec![(100, "linux-host-i".to_owned()), (101, "linux".to_owned())];
    assert_eq!(queue.scaler_owners().await?, shared);
    assert_eq!(queue.shown_owners().await?, shared);

    queue.placed(3, HOST_I, true, None).await?;
    assert_eq!(queue.demand().await?, (0, 2));
    queue.close().await
}

/// A runner that is placed for a job, or waits for a machine for it, keeps that job in
/// its pool and is no further room.
#[tokio::test]
async fn a_runner_on_its_way_is_room_for_one_job_only() -> Result<()> {
    let queue = Queue::new(&overflow_pools()).await?;
    for number in 0..3 {
        queue.placed(number, HOST_I, true, None).await?;
    }
    queue.linux_jobs(3).await?;
    assert_eq!(queue.demand().await?, (1, 2));
    queue.waiting_start(4).await?;
    assert_eq!(queue.demand().await?, (1, 2), "its request waits");
    queue.sql("DELETE FROM workload_intents WHERE status='queued'; DELETE FROM runners WHERE status='starting';").await?;
    queue.placed(3, HOST_I, false, None).await?;
    assert_eq!(queue.demand().await?, (1, 2), "its runner is placed");
    queue.close().await
}

/// One of a pool's two machines drops out, offline or draining: only the other's room
/// is left, and the runners without a job on a machine nobody hears from take none.
#[tokio::test]
async fn a_machine_that_drops_out_takes_its_room_with_it() -> Result<()> {
    let queue = Queue::new(&overflow_pools()).await?;
    queue
        .sql(&format!(
            "INSERT INTO profile_host_selectors (profile_id,kind,host_id) VALUES ('{PINNED_PROFILE}','host','{HOST_E}');"
        ))
        .await?;
    queue.linux_jobs(10).await?;
    assert_eq!(
        queue.demand().await?,
        (8, 2),
        "four runners on each of two machines"
    );

    queue.placed(0, HOST_I, false, None).await?;
    queue
        .sql(&format!(
            "UPDATE fleet_hosts SET lifecycle_state='draining' WHERE id='{HOST_I}';"
        ))
        .await?;
    assert_eq!(
        queue.demand().await?,
        (5, 5),
        "host-e, and the runner that waits on the draining host-i"
    );

    queue
        .sql(&format!(
            "UPDATE fleet_hosts SET lifecycle_state='active',last_heartbeat_at=last_heartbeat_at-600000 WHERE id='{HOST_I}';"
        ))
        .await?;
    assert_eq!(queue.demand().await?, (4, 6), "host-e only");

    queue
        .sql(&format!(
            "UPDATE fleet_hosts SET last_heartbeat_at=last_heartbeat_at+600000 WHERE id='{HOST_I}';"
        ))
        .await?;
    assert_eq!(queue.demand().await?, (8, 2), "host-i is back");
    queue.close().await
}

/// Other pools' runners on the machine take its room too, and memory limits it as CPU
/// does.
#[tokio::test]
async fn the_scarcest_budget_and_other_pools_runners_limit_the_room() -> Result<()> {
    let queue = Queue::new(&overflow_pools()).await?;
    queue.linux_jobs(6).await?;
    assert_eq!(queue.demand().await?, (4, 2));
    // 32 GiB hold two runners of 16.
    queue
        .sql(&format!(
            "UPDATE pool_execution_profiles SET memory_mib=16384 WHERE id='{PINNED_PROFILE}';"
        ))
        .await?;
    assert_eq!(queue.demand().await?, (2, 4));
    queue.placed(0, HOST_I, true, None).await?;
    queue.sql("UPDATE runners SET pool_id='linux';").await?;
    assert_eq!(queue.demand().await?, (1, 5));
    queue.close().await
}

/// Two platforms on one machine share its budget: their room is not added up.
#[tokio::test]
async fn platforms_that_share_a_machine_share_its_room() -> Result<()> {
    let mut sql = overflow_pools();
    sql.push_str(&platform(
        "31600000-0000-4000-8000-0000000000a2",
        "linux-host-i",
        "native_process",
        "linux",
        "x64",
        "target-gh",
    ));
    write!(
        sql,
        "UPDATE pool_execution_profiles SET cpu_millis=4000 WHERE pool_id='linux-host-i';
         INSERT INTO profile_host_selectors (profile_id,kind,host_id) VALUES ('31600000-0000-4000-8000-0000000000a2','host','{HOST_I}');
         INSERT INTO host_backends (id,host_id,domain_id,runtime_kind,execution_os,architecture,readiness,enabled,created_at,updated_at)
           VALUES ('{HOST_I}-native','{HOST_I}','{HOST_I}-root','native_process','linux','x64','ready',1,1,1);
         UPDATE host_target_grants SET allow_native=1;"
    )?;
    let queue = Queue::new(&sql).await?;
    queue.linux_jobs(6).await?;
    assert_eq!(queue.demand().await?, (4, 2));
    queue.close().await
}

/// A pool that is not pinned, or may use the built-in host, has the room it had: its
/// maximum less its busy runners.
#[tokio::test]
async fn only_a_pinned_pool_on_machines_only_is_limited() -> Result<()> {
    for change in [
        "DELETE FROM profile_host_selectors;",
        "UPDATE pool_execution_profiles SET placement='machines_first' WHERE pool_id='linux-host-i';",
        "UPDATE pool_execution_profiles SET placement='host_first' WHERE pool_id='linux-host-i';",
        "UPDATE pool_execution_profiles SET enabled=0 WHERE pool_id='linux-host-i';",
    ] {
        let queue = Queue::new(&overflow_pools()).await?;
        queue.sql(change).await?;
        queue.linux_jobs(10).await?;
        assert_eq!(queue.demand().await?, (10, 0), "{change}");
        queue.close().await?;
    }
    Ok(())
}

/// A tag pins a pool as a machine does.
#[tokio::test]
async fn a_pool_pinned_by_a_tag_is_limited_to_the_machines_with_it() -> Result<()> {
    let queue = Queue::new(&overflow_pools()).await?;
    queue
        .sql(&format!(
            "DELETE FROM profile_host_selectors;
             INSERT INTO profile_host_selectors (profile_id,kind,tag_key,tag_value) VALUES ('{PINNED_PROFILE}','tag','size','big');
             UPDATE fleet_hosts SET tags_json='{{\"size\":\"big\"}}' WHERE id='{HOST_E}';"
        ))
        .await?;
    queue.linux_jobs(6).await?;
    assert_eq!(queue.demand().await?, (4, 2));
    queue.close().await
}

/// Jobs that ask for a runner of their own run (#409) overflow in the same way. A plain
/// runner without a job makes way for one on a machine that takes new work.
#[tokio::test]
async fn jobs_of_a_run_overflow_when_the_pinned_machine_is_full() -> Result<()> {
    let queue = Queue::new(&overflow_pools()).await?;
    queue
        .sql("UPDATE runner_pools SET labels='[\"shared\"]',per_run_runners=1;")
        .await?;
    for number in 0..3 {
        queue.placed(number, HOST_I, true, None).await?;
    }
    queue.placed(3, HOST_I, false, None).await?;
    let start = now_millis() - 60_000;
    for index in 0..3 {
        queue
            .github_job(100 + index, r#"["shared--run-20"]"#, start + index)
            .await?;
    }
    let first = vec![
        (100, "linux-host-i".to_owned()),
        (101, "linux".to_owned()),
        (102, "linux".to_owned()),
    ];
    assert_eq!(
        queue.scaler_owners().await?,
        first,
        "the idle one makes way"
    );

    // It doesn't when GitHub has long given no answer about it (#434).
    queue
        .sql(
            "INSERT INTO runner_events (id,runner_id,event,message,created_at)
               SELECT 'unanswered',id,'runner.github_unanswered_limit','no answer',1 FROM runners WHERE busy=0;",
        )
        .await?;
    let owners = queue.scaler_owners().await?;
    assert!(owners.iter().all(|(_, pool)| pool == "linux"), "{owners:?}");
    queue
        .sql("DELETE FROM runner_events WHERE id='unanswered';")
        .await?;

    queue
        .sql("UPDATE runners SET target_run_id=20,target_run_label='shared--run-20' WHERE busy=0;")
        .await?;
    assert_eq!(queue.scaler_owners().await?, first, "it is the run's own");

    queue
        .sql("UPDATE runners SET busy=1,status='busy';")
        .await?;
    assert!(
        queue
            .scaler_owners()
            .await?
            .iter()
            .all(|(_, pool)| pool == "linux")
    );
    queue.close().await
}

/// With no room in any pool the jobs wait in the first one below its maximum, as before:
/// a job of a run needs a start request there to have its turn when a machine has room.
#[tokio::test]
async fn with_every_pool_full_the_pinned_pool_keeps_the_jobs() -> Result<()> {
    let queue = Queue::new(&overflow_pools()).await?;
    for number in 0..4 {
        queue.placed(number, HOST_I, true, None).await?;
    }
    queue
        .sql("UPDATE runner_pools SET max_count=0 WHERE id='linux';")
        .await?;
    queue.linux_jobs(2).await?;
    assert_eq!(queue.demand().await?, (2, 0));
    assert!(
        queued_job_ownership(&queue.db)
            .await?
            .iter()
            .all(|owner| !owner.over_capacity),
        "they wait there for a machine"
    );
    queue.close().await
}

/// The mismatch between a pinned pool's maximum and its machines' budgets is a matter
/// of settings (#400): runners, and a machine that is offline, change nothing.
#[tokio::test]
async fn a_maximum_above_what_the_pinned_machines_hold_is_named() -> Result<()> {
    let queue = Queue::new(&overflow_pools()).await?;
    queue.placed(0, HOST_I, true, None).await?;
    queue
        .sql("UPDATE fleet_hosts SET last_heartbeat_at=1;")
        .await?;
    let over = pools_over_their_machines(&queue.db).await?;
    let [pool] = over.as_slice() else {
        anyhow::bail!("only the pinned pool: {over:?}");
    };
    assert_eq!(
        (pool.pool_id.as_str(), pool.max_count, pool.fits),
        ("linux-host-i", 20, 4)
    );
    queue
        .sql("UPDATE runner_pools SET max_count=4 WHERE id='linux-host-i';")
        .await?;
    assert_eq!(pools_over_their_machines(&queue.db).await?, []);
    queue.close().await
}

/// A pool with two platforms on two machines has, for a job, the room of the platforms
/// that run it: a free Mac is none for a Linux job, and the other way round.
#[tokio::test]
async fn a_free_mac_is_no_room_for_a_linux_job() -> Result<()> {
    let mut sql = overflow_pools();
    let on_mac = "31600000-0000-4000-8000-0000000000a2";
    sql.push_str(&platform(
        on_mac,
        "linux-host-i",
        "tart_vm",
        "macos",
        "arm64",
        "target-gh",
    ));
    sql.push_str(&platform(
        "31600000-0000-4000-8000-0000000000b2",
        "linux",
        "tart_vm",
        "macos",
        "arm64",
        "target-gh",
    ));
    write!(
        sql,
        "UPDATE pool_execution_profiles SET cpu_millis=4000 WHERE id='{on_mac}';
         INSERT INTO profile_host_selectors (profile_id,kind,host_id) VALUES ('{on_mac}','host','{MAC}');"
    )?;
    let queue = Queue::new(&sql).await?;
    for number in 0..3 {
        queue.placed(number, HOST_I, true, None).await?;
    }
    queue.linux_jobs(3).await?;
    assert_eq!(queue.demand().await?, (1, 2), "one place on host-i");

    // The macOS jobs still have the Mac's four places; the fifth goes on.
    let now = now_millis();
    for id in 200..205 {
        queue
            .github_job(id, r#"["self-hosted","macos"]"#, now + id)
            .await?;
    }
    assert_eq!(queue.demand().await?, (5, 3), "four on the Mac");

    // With host-i full every Linux job goes on; the macOS jobs stay.
    queue.placed(3, HOST_I, true, None).await?;
    assert_eq!(queue.demand().await?, (4, 4));
    queue.close().await
}

/// A pinned machine without a grant for the pool's repository can't hold its runners.
#[tokio::test]
async fn a_pinned_machine_without_a_grant_holds_none() -> Result<()> {
    let queue = Queue::new(&overflow_pools()).await?;
    queue
        .sql(&format!(
            "INSERT INTO profile_host_selectors (profile_id,kind,host_id) VALUES ('{PINNED_PROFILE}','host','{HOST_E}');"
        ))
        .await?;
    assert_eq!(pools_over_their_machines(&queue.db).await?[0].fits, 8);
    queue
        .sql(&format!(
            "UPDATE host_target_grants SET revoked_at=1 WHERE host_id='{HOST_E}';"
        ))
        .await?;
    assert_eq!(pools_over_their_machines(&queue.db).await?[0].fits, 4);
    queue.close().await
}

/// A plain runner GitHub has long given no answer about (#434) is still a place for a
/// plain job, which may go to it: only a run can't wait for it to make way.
#[tokio::test]
async fn a_runner_github_gives_no_answer_about_is_still_room_for_a_plain_job() -> Result<()> {
    let queue = Queue::new(&overflow_pools()).await?;
    for number in 0..3 {
        queue.placed(number, HOST_I, true, None).await?;
    }
    queue.placed(3, HOST_I, false, None).await?;
    queue
        .sql(
            "INSERT INTO runner_events (id,runner_id,event,message,created_at)
               SELECT 'unanswered',id,'runner.github_unanswered_limit','no answer',1 FROM runners WHERE busy=0;",
        )
        .await?;
    queue.linux_jobs(2).await?;
    assert_eq!(queue.demand().await?, (1, 1));
    queue.close().await
}

/// A plain runner that makes way for a job of a run leaves service at once, and its
/// machine gives the room back later. In between the room is still the pool's, or the
/// job would go to another pool and the runner had left for nothing (#409). It counts
/// once, before, during and after.
#[tokio::test]
async fn the_place_of_a_runner_that_leaves_stays_the_pools() -> Result<()> {
    let id = "40000000-0000-4000-8000-000000000003";
    let steps = [
        ("idle", String::new()),
        (
            "leaving",
            format!(
                "UPDATE runners SET status='offline',deleted_at=unixepoch()*1000,updated_at=unixepoch()*1000 WHERE id='{id}';
                 UPDATE workload_placements SET state='stopping' WHERE id='{id}';"
            ),
        ),
        (
            "proven gone, its room still held",
            format!(
                "UPDATE workload_placements SET state='cleaned',local_absence_proven_at=2,delayed_starts_excluded_at=2 WHERE id='{id}';"
            ),
        ),
        (
            "released",
            format!(
                "UPDATE capacity_allocations SET state='released',released_at=2 WHERE placement_id='{id}';"
            ),
        ),
    ];
    for labels in [r#"["shared--run-20"]"#, r#"["shared"]"#] {
        let queue = Queue::new(&overflow_pools()).await?;
        queue
            .sql("UPDATE runner_pools SET labels='[\"shared\"]',per_run_runners=1;")
            .await?;
        for number in 0..3 {
            queue.placed(number, HOST_I, true, None).await?;
        }
        queue.placed(3, HOST_I, false, None).await?;
        let start = now_millis() - 60_000;
        for index in 0..2 {
            queue.github_job(100 + index, labels, start + index).await?;
        }
        for (step, sql) in &steps {
            queue.sql(sql).await?;
            assert_eq!(queue.demand().await?, (1, 1), "{labels}: {step}");
        }
        queue.close().await?;
    }
    Ok(())
}

/// The room of a runner that left service is no longer waited for once its machine has
/// not given it back for ten minutes, nor on a machine that takes no new work.
#[tokio::test]
async fn a_place_that_does_not_come_back_is_no_room() -> Result<()> {
    let queue = Queue::new(&overflow_pools()).await?;
    for number in 0..3 {
        queue.placed(number, HOST_I, true, None).await?;
    }
    queue.placed(3, HOST_I, false, None).await?;
    queue.linux_jobs(1).await?;
    queue
        .sql(
            "UPDATE runners SET status='offline',deleted_at=unixepoch()*1000,updated_at=unixepoch()*1000 WHERE busy=0;
             UPDATE workload_placements SET state='stopping' WHERE id IN (SELECT id FROM runners WHERE busy=0);",
        )
        .await?;
    assert_eq!(queue.demand().await?, (1, 0));

    queue
        .sql(&format!(
            "UPDATE fleet_hosts SET lifecycle_state='draining' WHERE id='{HOST_I}';"
        ))
        .await?;
    assert_eq!(queue.demand().await?, (0, 1), "draining");

    queue
        .sql(&format!(
            "UPDATE fleet_hosts SET lifecycle_state='active' WHERE id='{HOST_I}';
             UPDATE runners SET deleted_at=deleted_at-660000,updated_at=updated_at-660000 WHERE busy=0;"
        ))
        .await?;
    assert_eq!(queue.demand().await?, (0, 1), "stuck");
    queue.close().await
}

/// A runner that was started for a run takes no other jobs, so its place is no room for
/// a plain job while it has none.
#[tokio::test]
async fn a_runner_for_a_run_is_no_room_for_a_plain_job() -> Result<()> {
    let queue = Queue::new(&overflow_pools()).await?;
    for number in 0..3 {
        queue.placed(number, HOST_I, true, None).await?;
    }
    queue.placed(3, HOST_I, false, Some(20)).await?;
    queue.linux_jobs(1).await?;
    assert_eq!(queue.demand().await?, (0, 1));
    queue.close().await
}

/// A runner that was started for a run takes only the jobs that ask for that run's label,
/// so its place is no room for another run's job, however old. The run's own jobs still
/// count it, once.
#[tokio::test]
async fn a_runner_for_a_run_is_room_for_that_run_only() -> Result<()> {
    let queue = Queue::new(&overflow_pools()).await?;
    queue.two_runs().await?;
    for number in 0..3 {
        queue.placed(number, HOST_I, true, None).await?;
    }
    queue.placed(3, HOST_I, false, Some(20)).await?;
    queue
        .sql("UPDATE runners SET target_run_label='Shared--run-20' WHERE target_run_id=20;")
        .await?;
    queue.job_of(100, Some(21)).await?;
    queue.job_of(101, Some(20)).await?;
    queue.job_of(102, Some(20)).await?;
    let pools = |first: [&str; 3]| {
        first
            .into_iter()
            .zip(100..)
            .map(|(pool, job)| (job, pool.to_owned()))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        queue.scaler_owners().await?,
        pools(["linux", "linux-host-i", "linux"])
    );

    // With a free place besides, that one goes to the oldest job.
    queue
        .sql("UPDATE workload_placements SET state='cleaned',local_absence_proven_at=2,delayed_starts_excluded_at=2 WHERE id LIKE '%00';
              UPDATE capacity_allocations SET state='released',released_at=2 WHERE placement_id LIKE '%00';
              UPDATE runners SET status='offline',deleted_at=1 WHERE id LIKE '%00';")
        .await?;
    assert_eq!(
        queue.scaler_owners().await?,
        pools(["linux-host-i", "linux-host-i", "linux"])
    );
    queue.close().await
}

/// A waiting runner whose run has no queued job is room for nobody: a job of another run
/// and a plain job share what is left.
#[tokio::test]
async fn a_runner_whose_run_has_no_job_is_room_for_nobody() -> Result<()> {
    let queue = Queue::new(&overflow_pools()).await?;
    queue.two_runs().await?;
    for number in 0..2 {
        queue.placed(number, HOST_I, true, None).await?;
    }
    queue.placed(3, HOST_I, false, Some(20)).await?;
    queue.job_of(100, Some(21)).await?;
    queue.job_of(101, None).await?;
    assert_eq!(
        queue.scaler_owners().await?,
        [(100, "linux-host-i".to_owned()), (101, "linux".to_owned())]
    );
    queue.close().await
}

/// A run's runner that has had its job takes no other: until its machine has cleaned up,
/// its place is on its way back and is anybody's. One that GitHub has just given a job,
/// while it isn't marked busy yet, is room for nobody.
#[tokio::test]
async fn a_runner_that_had_its_job_is_no_longer_its_runs() -> Result<()> {
    let queue = Queue::new(&overflow_pools()).await?;
    queue.two_runs().await?;
    for number in 0..3 {
        queue.placed(number, HOST_I, true, None).await?;
    }
    queue.placed(3, HOST_I, false, Some(20)).await?;
    queue.job_of(99, Some(20)).await?;
    queue
        .sql("UPDATE runners SET ephemeral=1,last_job_id=99 WHERE busy=0;
              UPDATE workflow_jobs SET status='completed',completed_at=unixepoch()*1000,runner_name=(SELECT name FROM runners WHERE busy=0) WHERE id=99;")
        .await?;
    queue.job_of(100, Some(21)).await?;
    queue.job_of(101, Some(20)).await?;
    assert_eq!(
        queue.scaler_owners().await?,
        [(100, "linux-host-i".to_owned()), (101, "linux".to_owned())],
        "the older run gets the place that comes back"
    );

    // Its machine takes no new work: nothing can use the place.
    queue
        .sql(&format!(
            "UPDATE fleet_hosts SET lifecycle_state='draining' WHERE id='{HOST_I}';"
        ))
        .await?;
    let elsewhere = [(100, "linux".to_owned()), (101, "linux".to_owned())];
    assert_eq!(queue.scaler_owners().await?, elsewhere, "draining");

    queue
        .sql(&format!(
            "UPDATE fleet_hosts SET lifecycle_state='active' WHERE id='{HOST_I}';
             UPDATE workflow_jobs SET status='in_progress',completed_at=NULL WHERE id=99;"
        ))
        .await?;
    assert_eq!(queue.scaler_owners().await?, elsewhere, "it has its job");

    // Its job ended long ago and the machine still hasn't given the place back.
    queue
        .sql("UPDATE workflow_jobs SET status='completed',completed_at=unixepoch()*1000-660000 WHERE id=99;")
        .await?;
    assert_eq!(queue.scaler_owners().await?, elsewhere, "stuck");
    queue.close().await
}

/// A run's runner from before its machine started anew holds a place under the pool's
/// maximum. It is taken off once, and is no runner for its run.
#[tokio::test]
async fn a_runner_its_machine_forgot_is_taken_off_once() -> Result<()> {
    let queue = Queue::new(&overflow_pools()).await?;
    queue.two_runs().await?;
    for number in 0..3 {
        queue.placed(number, HOST_I, false, Some(20)).await?;
    }
    queue
        .sql(&format!(
            "UPDATE runner_pools SET max_count=4 WHERE id='linux-host-i';
             UPDATE fleet_hosts SET epoch=epoch+1 WHERE id='{HOST_I}';"
        ))
        .await?;
    queue.job_of(100, None).await?;
    assert_eq!(queue.demand().await?, (1, 0), "one place is free");
    queue.job_of(101, Some(20)).await?;
    assert_eq!(queue.demand().await?, (1, 1), "and only one");
    queue.close().await
}

/// Two platforms of different size on one machine: the room is that of the one with the
/// most places, as in the pool's automatic maximum, whichever was made first.
#[tokio::test]
async fn the_smaller_platform_on_a_shared_machine_decides_the_room() -> Result<()> {
    let small = "31600000-0000-4000-8000-0000000000a2";
    let mut sql = overflow_pools();
    sql.push_str(&platform(
        small,
        "linux-host-i",
        "native_process",
        "linux",
        "x64",
        "target-gh",
    ));
    write!(
        sql,
        "UPDATE pool_execution_profiles SET cpu_millis=16000 WHERE id='{PINNED_PROFILE}';
         UPDATE pool_execution_profiles SET cpu_millis=4000 WHERE id='{small}';
         UPDATE runner_pools SET max_count=4 WHERE id='linux-host-i';
         INSERT INTO profile_host_selectors (profile_id,kind,host_id) VALUES ('{small}','host','{HOST_I}');
         INSERT INTO host_backends (id,host_id,domain_id,runtime_kind,execution_os,architecture,readiness,enabled,created_at,updated_at)
           VALUES ('{HOST_I}-native','{HOST_I}','{HOST_I}-root','native_process','linux','x64','ready',1,1,1);
         UPDATE host_target_grants SET allow_native=1;"
    )?;
    let queue = Queue::new(&sql).await?;
    queue.linux_jobs(6).await?;
    assert_eq!(queue.demand().await?, (4, 2));
    assert_eq!(pools_over_their_machines(&queue.db).await?, []);
    queue.close().await
}

/// A large platform that runs on two machines and a small one on one of them: the large
/// one doesn't take the machine on which the small one has more places.
#[tokio::test]
async fn a_large_platform_leaves_the_small_one_its_machine() -> Result<()> {
    let large = "31600000-0000-4000-8000-0000000000a2";
    for shared in [HOST_I, HOST_E] {
        let mut sql = overflow_pools();
        sql.push_str(&platform(
            large,
            "linux-host-i",
            "native_process",
            "linux",
            "x64",
            "target-gh",
        ));
        write!(
            sql,
            "UPDATE pool_execution_profiles SET cpu_millis=8000 WHERE id='{PINNED_PROFILE}';
             UPDATE pool_execution_profiles SET cpu_millis=16000 WHERE id='{large}';
             UPDATE profile_host_selectors SET host_id='{shared}' WHERE profile_id='{PINNED_PROFILE}';
             INSERT INTO profile_host_selectors (profile_id,kind,host_id)
               VALUES ('{large}','host','{HOST_I}'),('{large}','host','{HOST_E}');
             INSERT INTO host_backends (id,host_id,domain_id,runtime_kind,execution_os,architecture,readiness,enabled,created_at,updated_at)
               VALUES ('{HOST_I}-native','{HOST_I}','{HOST_I}-root','native_process','linux','x64','ready',1,1,1),
                      ('{HOST_E}-native','{HOST_E}','{HOST_E}-root','native_process','linux','x64','ready',1,1,1);
             UPDATE host_target_grants SET allow_native=1;"
        )?;
        let queue = Queue::new(&sql).await?;
        queue.linux_jobs(6).await?;
        assert_eq!(queue.demand().await?, (3, 3), "small ones on {shared}");
        queue.close().await?;
    }
    Ok(())
}

/// A machine has no room for a platform that needs the Docker socket, or a desktop
/// session, without that grant: placement would refuse it.
#[tokio::test]
async fn a_pinned_machine_without_the_special_grant_has_no_room() -> Result<()> {
    for (needs, grant) in [
        ("requires_docker_socket", "allow_docker_socket"),
        ("requires_interactive", "allow_interactive"),
    ] {
        let queue = Queue::new(&overflow_pools()).await?;
        queue
            .sql(&format!(
                "UPDATE pool_execution_profiles SET {needs}=1 WHERE id='{PINNED_PROFILE}';
                 UPDATE host_target_grants SET {grant}=0;"
            ))
            .await?;
        queue.linux_jobs(2).await?;
        assert_eq!(queue.demand().await?, (0, 2), "{grant}: no");
        assert_eq!(pools_over_their_machines(&queue.db).await?[0].fits, 0);
        queue
            .sql(&format!("UPDATE host_target_grants SET {grant}=1;"))
            .await?;
        assert_eq!(queue.demand().await?, (2, 0), "{grant}: yes");
        assert_eq!(pools_over_their_machines(&queue.db).await?[0].fits, 4);
        queue.close().await?;
    }
    Ok(())
}
