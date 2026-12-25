//! #461: the warning that jobs wait while places on the pool's machines stand empty.

use anyhow::{Context as _, Result};
use gridops_core::fleet_health::{
    Concern, ConcernSubject, Severity,
    testdata::{self, JobSeed, SampleSeed, SeededFleet},
};
use sqlx::SqlitePool;

use super::health_live::collect_live;

const NOW: i64 = 1_800_000_000_000;
const MINUTE: i64 = 60_000;

struct Waiting {
    db: SqlitePool,
    seeded: SeededFleet,
    directory: tempfile::TempDir,
}

impl Waiting {
    /// The start request of runner `r1`.
    async fn requested(&self, status: &str) -> Result<()> {
        self.run(&format!(
            "INSERT INTO fleet_operations (id,kind,principal_kind,principal_scope,idempotency_key,request_hash,status,created_at,updated_at)
               VALUES ('i1','submit_workload','autoscaler','autoscaler:test','i1','test','succeeded',1,1);
             INSERT INTO workload_intents (id,workload_id,generation,kind,pool_id,profile_id,target_id,expected_profile_revision,status,created_at,updated_at)
               SELECT 'i1','r1',1,'ci_runner',pool_id,id,'{}',1,'{status}',1,1 FROM pool_execution_profiles WHERE pool_id='{}' LIMIT 1",
            self.seeded.target_id, self.seeded.pool_id
        ))
        .await
    }

    /// Two machines with ten places each, a limit of 16 with as many runners, and a job that
    /// has waited `waited` minutes.
    async fn new(waited: i64) -> Result<Self> {
        let directory = tempfile::Builder::new()
            .prefix("gridops-empty-")
            .tempdir()?;
        let db = gridops_core::connect_database_path(&directory.path().join("db.sqlite")).await?;
        let seeded = testdata::seed_fleet(&db).await?;
        let this = Self {
            db,
            seeded,
            directory,
        };
        for name in ["host-e", "host-i"] {
            let id = this.seeded.host(name)?.id.clone();
            let later = NOW + 60 * MINUTE;
            // A sample each minute, from an hour ago to ten minutes from now.
            let samples: Vec<_> = (-60..=10)
                .map(|minute| SampleSeed::at(NOW + minute * MINUTE))
                .collect();
            testdata::insert_samples(&this.db, this.seeded.host(name)?, &samples).await?;
            this.run(&format!(
                "INSERT INTO host_target_grants (host_id,target_id,allow_schedule) VALUES ('{id}','{}',1);
                 UPDATE host_resource_domains SET cpu_millis=20000,memory_mib=65536 WHERE host_id='{id}';
                 UPDATE fleet_hosts SET last_inventory_at={later},authority_expires_at={later},pressure_state='normal' WHERE id='{id}';",
                this.seeded.target_id
            ))
            .await?;
        }
        this.run("UPDATE pool_execution_profiles SET all_authorized_hosts=1; UPDATE runner_pools SET max_count=16;")
            .await?;
        for runner in 0..16 {
            this.run(&format!(
                "INSERT INTO runners (id,pool_id,name,status,created_at,updated_at) VALUES ('r{runner}','{}','r{runner}','busy',1,1);",
                this.seeded.pool_id
            ))
            .await?;
        }
        let job = JobSeed::queued(1, "unit tests", NOW - waited * MINUTE);
        testdata::insert_jobs(&this.db, &this.seeded, &[job]).await?;
        Ok(this)
    }

    async fn run(&self, sql: &str) -> Result<()> {
        sqlx::raw_sql(sqlx::AssertSqlSafe(sql.to_owned()))
            .execute(&self.db)
            .await?;
        Ok(())
    }

    async fn warning_at(&self, now: i64) -> Result<Option<Concern>> {
        let key = format!("empty-places:{}", self.seeded.pool_id);
        Ok(collect_live(&self.db, now)
            .await?
            .2
            .into_iter()
            .find(|concern| concern.key == key))
    }

    async fn detail(&self) -> Result<String> {
        Ok(self.warning_at(NOW).await?.context("a warning")?.detail)
    }

    async fn close(self) -> Result<()> {
        self.db.close().await;
        self.directory.close()?;
        Ok(())
    }
}

#[tokio::test]
async fn a_limit_below_the_places_is_named_after_two_minutes_until_it_is_raised() -> Result<()> {
    let f = Waiting::new(1).await?;
    assert_eq!(
        f.warning_at(NOW).await?,
        None,
        "the job has waited one minute"
    );
    let raised = NOW + 2 * MINUTE;
    let warning = f.warning_at(raised).await?.context("after three minutes")?;
    assert_eq!(warning.severity, Severity::Warning);
    assert_eq!(
        warning.subject,
        ConcernSubject::Pool(f.seeded.pool_id.clone())
    );
    assert_eq!(warning.since, Some(NOW - MINUTE));
    assert_eq!(
        warning.title,
        "linux-docker: 20 places are empty while 1 job waits"
    );
    assert_eq!(
        warning.detail,
        "host-e has had 10 empty places for 3 min: the pool's maximum is too low; \
         host-i has had 10 empty places for 3 min: the pool's maximum is too low."
    );

    // Someone raises the limit: gone at once. Still empty two minutes later, it is the refill.
    f.run(&format!(
        "UPDATE runner_pools SET max_count=40;
         INSERT INTO audit_events (id,actor_label,action,target_type,target_id,metadata,created_at)
         VALUES ('raised','admin','fleet.pool.capacity_saved','runner_pool','{}','{{}}',{raised});",
        f.seeded.pool_id
    ))
    .await?;
    assert_eq!(f.warning_at(raised).await?, None, "just raised");
    let later = raised + 2 * MINUTE;
    let warning = f.warning_at(later).await?.context("still empty")?;
    assert!(
        warning.detail.contains("refilling takes too long"),
        "{}",
        warning.detail
    );
    f.close().await
}

#[tokio::test]
async fn there_is_no_warning_when_no_job_lacks_a_runner_or_no_place_is_free() -> Result<()> {
    let f = Waiting::new(5).await?;
    assert!(f.warning_at(NOW).await?.is_some());
    // `started_at` can be set on a job that still waits.
    f.run(&format!("UPDATE workflow_jobs SET started_at={NOW}"))
        .await?;
    assert!(f.warning_at(NOW).await?.is_some(), "still queued");
    f.run("UPDATE workflow_jobs SET runner_name='r1'").await?;
    assert_eq!(f.warning_at(NOW).await?, None, "it has a runner");
    f.run("UPDATE workflow_jobs SET runner_name=NULL,status='waiting'")
        .await?;
    assert_eq!(
        f.warning_at(NOW).await?,
        None,
        "it waits for something else"
    );
    f.run("UPDATE workflow_jobs SET status='queued'; UPDATE host_resource_domains SET cpu_millis=1000")
        .await?;
    assert_eq!(f.warning_at(NOW).await?, None, "no place on any machine");
    f.close().await
}

#[tokio::test]
async fn a_machine_that_takes_no_runners_is_named_with_its_reason() -> Result<()> {
    let f = Waiting::new(5).await?;
    f.run("UPDATE runner_pools SET max_count=40").await?;
    let one = f.seeded.host("host-e")?.id.clone();
    for (change, reason) in [
        (
            "lifecycle_state='draining'",
            "paused, draining or in maintenance",
        ),
        (
            "lifecycle_state='active',last_heartbeat_at=1",
            "sends no heartbeat",
        ),
        (
            &format!("last_heartbeat_at={NOW},pressure_state='pressured'"),
            "isn't ready",
        ),
    ] {
        f.run(&format!("UPDATE fleet_hosts SET {change} WHERE id='{one}'"))
            .await?;
        let detail = f.detail().await?;
        let (first, second) = detail.split_once("; ").context("both machines")?;
        assert!(
            first.starts_with("host-e") && first.contains(reason),
            "{detail}"
        );
        assert!(second.contains("refilling takes too long"), "{detail}");
    }
    // Only machines someone took out: worth knowing, not a fault.
    f.run("UPDATE fleet_hosts SET lifecycle_state='draining'")
        .await?;
    let warning = f.warning_at(NOW).await?.context("both drain")?;
    assert_eq!(warning.severity, Severity::Info);
    f.close().await
}

#[tokio::test]
async fn a_job_with_a_runner_on_its_way_needs_no_place() -> Result<()> {
    let f = Waiting::new(5).await?;
    f.run(
        "UPDATE runner_pools SET max_count=40; UPDATE runners SET status='starting' WHERE id='r1'",
    )
    .await?;
    assert_eq!(
        f.warning_at(NOW).await?,
        None,
        "its runner is being started"
    );
    // Recorded as starting too, but no machine has taken it: the places are empty for it.
    f.requested("queued").await?;
    assert!(f.warning_at(NOW).await?.is_some(), "it waits for a machine");
    f.run(
        "UPDATE workload_intents SET status='cancelled';
         UPDATE runners SET status='online',ephemeral=1,last_job_id=(SELECT MIN(id) FROM workflow_jobs) WHERE id='r1'",
    )
    .await?;
    assert!(f.warning_at(NOW).await?.is_some(), "it has had its job");
    f.run("UPDATE runners SET last_job_id=NULL WHERE id='r1'")
        .await?;
    assert_eq!(f.warning_at(NOW).await?, None, "it is ready for one");
    let second = JobSeed::queued(2, "lint", NOW - 3 * MINUTE);
    testdata::insert_jobs(&f.db, &f.seeded, &[second]).await?;
    let warning = f.warning_at(NOW).await?.context("the second has none")?;
    assert_eq!(warning.since, Some(NOW - 3 * MINUTE));
    f.close().await
}

/// While a machine prepares a runner, its placement and its row both say so: it covers one
/// job, not two. Once nobody knows what became of it, it covers none.
#[tokio::test]
async fn a_runner_being_prepared_covers_one_job() -> Result<()> {
    let f = Waiting::new(5).await?;
    f.run(
        "UPDATE runner_pools SET max_count=40; UPDATE runners SET status='starting' WHERE id='r1'",
    )
    .await?;
    f.requested("admitted").await?;
    let since = NOW - 5 * MINUTE;
    f.run(&format!(
        "INSERT INTO workload_placements (id,intent_id,workload_id,generation,host_id,backend_id,host_epoch,profile_revision,target_id,config_snapshot_json,cpu_millis,memory_mib,disk_bytes,state,created_at,updated_at)
           SELECT 'p1','i1','r1',1,host_id,id,1,1,'{}','{{}}',1000,1024,0,'preparing',{since},{since} FROM host_backends WHERE host_id='{}' LIMIT 1",
        f.seeded.target_id,
        f.seeded.host("host-e")?.id
    ))
    .await?;
    for state in ["preparing", "registering"] {
        f.run(&format!("UPDATE workload_placements SET state='{state}'"))
            .await?;
        assert_eq!(f.warning_at(NOW).await?, None, "{state}: its own job");
    }
    let second = JobSeed::queued(2, "lint", NOW - 3 * MINUTE);
    testdata::insert_jobs(&f.db, &f.seeded, &[second]).await?;
    let warning = f.warning_at(NOW).await?.context("the second has none")?;
    assert_eq!(warning.since, Some(NOW - 3 * MINUTE));
    f.run(
        "UPDATE workflow_jobs SET status='completed' WHERE id=2;
         UPDATE workload_placements SET state='uncertain'",
    )
    .await?;
    assert!(f.warning_at(NOW).await?.is_some(), "nobody knows of it");
    f.close().await
}

#[tokio::test]
async fn paused_starts_and_a_machine_that_was_away_are_not_a_slow_refill() -> Result<()> {
    let f = Waiting::new(30).await?;
    f.run("UPDATE runner_pools SET max_count=40").await?;
    // The first machine is back since four minutes, the second since one.
    for (name, back) in [("host-e", 4), ("host-i", 1)] {
        f.run(&format!(
            "DELETE FROM host_samples WHERE host_id='{}' AND observed_at BETWEEN {} AND {}",
            f.seeded.host(name)?.id,
            NOW - 20 * MINUTE,
            NOW - back * MINUTE - 1
        ))
        .await?;
    }
    assert_eq!(
        f.detail().await?,
        "host-e has had 10 empty places for 4 min: refilling takes too long."
    );
    f.run("INSERT INTO settings (key,value,updated_at) VALUES ('provisioningPaused','true',1) ON CONFLICT (key) DO UPDATE SET value='true'")
        .await?;
    let warning = f.warning_at(NOW).await?.context("paused")?;
    assert_eq!(warning.severity, Severity::Info);
    assert!(
        warning.detail.contains("paused in Settings"),
        "{}",
        warning.detail
    );
    // Resumed a minute ago: the time of the pause is no slow refill.
    f.run(&format!(
        "UPDATE settings SET value='false',updated_at={} WHERE key='provisioningPaused'",
        NOW - MINUTE
    ))
    .await?;
    assert_eq!(f.warning_at(NOW).await?, None, "just resumed");
    f.close().await
}
