//! #259: a pass finishes each ended placement once and takes it off the
//! finish queue, so the next pass neither reads nor writes the settled
//! history. Every pass used to finish every ended placement ever made.

use super::*;
use gridops_core::connect_database_path;
use gridops_core::fleet_health::testdata::{self, SeededFleet};
use std::fs;

struct Harness {
    app: Reconciler,
    fleet: SeededFleet,
    directory: std::path::PathBuf,
}

impl Harness {
    async fn new() -> Result<Self> {
        let directory = std::env::temp_dir().join(format!(
            "gridops-fleet-finish-test-{}",
            uuid::Uuid::new_v4()
        ));
        let database = connect_database_path(&directory.join("gridops.sqlite")).await?;
        let fleet = testdata::seed_fleet(&database).await?;
        let config = Config::from_env()?;
        let app = Reconciler {
            github: GitHubClient::new(config.clone())?,
            config,
            database,
            bitbucket: BitbucketClient::new()?,
            gitlab: Arc::new(gridops_core::gitlab::fake::FakeGitLab::default()),
            vault: Vault::new([0; 32], b"reconciler-test".to_vec()),
            http: reqwest::Client::new(),
            pass: Arc::default(),
            tart: Arc::new(tart_lane::TartLane::new(
                Arc::default(),
                tart_lane::SLOT_WATCH_INTERVAL,
            )),
        };
        Ok(Self {
            app,
            fleet,
            directory,
        })
    }

    /// A placement in `state`, started, whose runner row has `runner`.
    /// Answers the runner id.
    async fn placement(&self, state: &str, runner: &str) -> Result<String> {
        let (operation, placement, workload) = (
            uuid::Uuid::new_v4().to_string(),
            uuid::Uuid::new_v4().to_string(),
            uuid::Uuid::new_v4().to_string(),
        );
        let host = &self.fleet.hosts[0];
        let at = now_millis() - 3_600_000;
        let mut tx = self.app.database.begin().await?;
        sqlx::query(
            "INSERT INTO runners (id,pool_id,name,status,created_at,updated_at) VALUES (?,?,?,?,?,?)",
        )
        .bind(&workload)
        .bind(&self.fleet.pool_id)
        .bind(format!("runner-{workload}"))
        .bind(runner)
        .bind(at)
        .bind(at)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO fleet_operations (id,kind,principal_kind,principal_scope,idempotency_key,request_hash,status,created_at,updated_at)
             VALUES (?1,'submit_workload','autoscaler','autoscaler:test',?1,'test','succeeded',?2,?2)",
        )
        .bind(&operation)
        .bind(at)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO workload_intents (id,workload_id,generation,kind,pool_id,profile_id,target_id,expected_profile_revision,status,created_at,updated_at)
             VALUES (?,?,1,'ci_runner',?,?,?,1,'admitted',?,?)",
        )
        .bind(&operation)
        .bind(&workload)
        .bind(&self.fleet.pool_id)
        .bind(&self.fleet.profile_id)
        .bind(&self.fleet.target_id)
        .bind(at)
        .bind(at)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO workload_placements (id,intent_id,workload_id,generation,host_id,backend_id,host_epoch,profile_revision,target_id,config_snapshot_json,cpu_millis,memory_mib,disk_bytes,state,created_at,updated_at)
             VALUES (?,?,?,1,?,?,1,1,?,'{}',2000,4096,0,?,?,?)",
        )
        .bind(&placement)
        .bind(&operation)
        .bind(&workload)
        .bind(&host.id)
        .bind(&host.backend_id)
        .bind(&self.fleet.target_id)
        .bind(state)
        .bind(at)
        .bind(at)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO host_commands (id,operation_id,scope,placement_id,host_id,backend_id,host_epoch,generation,kind,state,protocol_version,request_hash,payload_json,expected_revision,issued_at,deadline_at,idempotency_key)
             VALUES (?1,?2,'placement',?3,?4,?5,1,1,'start_runner','succeeded',1,'test','{}',1,?6,?7,?1)",
        )
        .bind(uuid::Uuid::new_v4().to_string())
        .bind(&operation)
        .bind(&placement)
        .bind(&host.id)
        .bind(&host.backend_id)
        .bind(at)
        .bind(at + 60_000)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(workload)
    }

    async fn queued_states(&self) -> Result<Vec<String>> {
        Ok(sqlx::query_scalar(
            "SELECT p.state FROM placement_finish_queue q JOIN workload_placements p ON p.id=q.placement_id
              ORDER BY p.state",
        )
        .fetch_all(&self.app.database)
        .await?)
    }

    async fn runner(&self, id: &str) -> Result<(String, i64)> {
        Ok(
            sqlx::query_as("SELECT status,updated_at FROM runners WHERE id=?")
                .bind(id)
                .fetch_one(&self.app.database)
                .await?,
        )
    }

    async fn finish(self) -> Result<()> {
        self.app.database.close().await;
        fs::remove_dir_all(self.directory)?;
        Ok(())
    }
}

#[tokio::test]
async fn a_pass_finishes_each_ended_placement_once() -> Result<()> {
    let h = Harness::new().await?;
    let mut failed_starts = Vec::new();
    for _ in 0..25 {
        failed_starts.push(h.placement("failed", "failed").await?);
    }
    // Cleaned, but its runner row is still in service: the pass retires it.
    let in_service = h.placement("cleaned", "online").await?;
    h.placement("uncertain", "deleted").await?;
    assert_eq!(h.queued_states().await?.len(), 27);

    fleet::tick(&h.app).await?;
    // Only the uncertain placement is left: it is cleaned up until it is
    // cleaned.
    assert_eq!(h.queued_states().await?, ["uncertain"]);
    assert_eq!(h.runner(&in_service).await?.0, "failed");

    // The next pass reads the queue, which holds nothing of the settled
    // history, and leaves it as it was.
    fleet::tick(&h.app).await?;
    assert_eq!(h.queued_states().await?, ["uncertain"]);

    // A late job event marks a retired runner busy again: the next pass
    // retires it again, as passes did when they finished every placement.
    sqlx::query("UPDATE runners SET busy=1,status='busy' WHERE id=?")
        .bind(&failed_starts[0])
        .execute(&h.app.database)
        .await?;
    fleet::tick(&h.app).await?;
    assert_eq!(h.runner(&failed_starts[0]).await?.0, "failed");
    assert_eq!(h.queued_states().await?, ["uncertain"]);
    h.finish().await
}

// ---------------------------------------------------------------------------
// #316: an uncertain placement on a machine. Through the machine of
// `gitlab_lifecycle_tests::Fleet` serving a GitHub organization pool, whose
// `pass` keeps the machine's work authority current as its agent does.
// ---------------------------------------------------------------------------

mod uncertain {
    use super::*;
    use crate::gitlab_lifecycle_tests::{Fleet, HOST, Logs};
    use gridops_core::fleet::ids::PlacementId;

    async fn set_state(fleet: &Fleet, placement: PlacementId, state: &str) -> Result<()> {
        sqlx::query("UPDATE workload_placements SET state=? WHERE id=?")
            .bind(state)
            .bind(placement.to_string())
            .execute(&fleet.setup.app.database)
            .await?;
        Ok(())
    }

    async fn placement_state(fleet: &Fleet, placement: PlacementId) -> Result<String> {
        Ok(
            sqlx::query_scalar("SELECT state FROM workload_placements WHERE id=?")
                .bind(placement.to_string())
                .fetch_one(&fleet.setup.app.database)
                .await?,
        )
    }

    /// The machine's work authority: until `expires`, or none.
    async fn authority(fleet: &Fleet, expires: Option<i64>) -> Result<()> {
        sqlx::query("UPDATE fleet_hosts SET authority_expires_at=? WHERE id=?")
            .bind(expires)
            .bind(HOST)
            .execute(&fleet.setup.app.database)
            .await?;
        Ok(())
    }

    /// The machine's count of refused commands, as fleet health reads it.
    async fn refused(fleet: &Fleet) -> Result<i64> {
        Ok(
            sqlx::query_scalar("SELECT refused_command_count FROM fleet_hosts WHERE id=?")
                .bind(HOST)
                .fetch_one(&fleet.setup.app.database)
                .await?,
        )
    }

    /// The warnings logged about the placement's cleanup.
    fn cleanup_warnings(logs: &Logs, placement: PlacementId) -> usize {
        let placement = placement.to_string();
        logs.text()
            .lines()
            .filter(|line| {
                line.contains("WARN") && line.contains(&placement) && line.contains("cleanup")
            })
            .count()
    }

    /// Waits out the end of the minute if it is near, so two passes fall in
    /// the same minute and the reconciler's second cleanup of the
    /// placement reuses the first one's idempotency key.
    async fn clear_of_a_minute_boundary() -> Result<()> {
        let into = now_millis().rem_euclid(60_000);
        if into > 50_000 {
            tokio::time::sleep(Duration::from_millis(u64::try_from(60_100 - into)?)).await;
        }
        Ok(())
    }

    /// Brief AC6: a cleanup refused because the machine has no work
    /// authority (it went offline) is no longer silent. Each pass's refusal
    /// is a warning naming the placement and the command, and is counted on
    /// the machine (handoff-A ruling 16). A cleanup whose key was already
    /// used (the same minute's, again) is a duplicate, which is benign: it
    /// is neither logged nor counted.
    #[tokio::test]
    async fn a_refused_cleanup_is_logged_and_counted_and_a_duplicate_is_not() -> Result<()> {
        let fleet = Fleet::github().await?;
        let (_, placement) = fleet.running().await?;
        set_state(&fleet, placement, "uncertain").await?;
        authority(&fleet, None).await?;
        let (logs, _guard) = Logs::capture();

        fleet::tick(&fleet.setup.app).await?;
        assert_eq!(
            cleanup_warnings(&logs, placement),
            1,
            "the refused cleanup is a warning naming the placement: {}",
            logs.text()
        );
        assert_eq!(refused(&fleet).await?, 1);
        fleet::tick(&fleet.setup.app).await?;
        assert_eq!(cleanup_warnings(&logs, placement), 2);
        assert_eq!(refused(&fleet).await?, 2);
        assert_eq!(fleet.commands(placement, "cleanup").await?, 0);

        clear_of_a_minute_boundary().await?;
        authority(&fleet, Some(now_millis() + 90_000)).await?;
        fleet::tick(&fleet.setup.app).await?;
        assert_eq!(fleet.commands(placement, "cleanup").await?, 1, "issued");
        fleet::tick(&fleet.setup.app).await?;
        assert_eq!(
            fleet.commands(placement, "cleanup").await?,
            1,
            "a duplicate"
        );
        assert_eq!(
            cleanup_warnings(&logs, placement),
            2,
            "neither an issued cleanup nor a duplicate is a warning: {}",
            logs.text()
        );
        assert_eq!(refused(&fleet).await?, 2);
        fleet.finish().await
    }

    /// Brief AC3 (the start issue) and AC4: a runner prepared on a machine
    /// while another placement on it is uncertain is neither registered
    /// with GitHub nor started, though the machine holds work authority. The
    /// uncertain placement's cleanup is issued, and once the agent's proof
    /// settles it, the next pass starts the runner.
    #[tokio::test]
    async fn a_prepared_runner_is_not_started_while_another_placement_on_its_machine_is_uncertain()
    -> Result<()> {
        let fleet = Fleet::github().await?;
        let (_, first) = fleet.running().await?;
        sqlx::query("UPDATE runner_pools SET min_count=2,desired_count=2 WHERE id='pool-gh'")
            .execute(&fleet.setup.app.database)
            .await?;
        let mut second = None;
        for _ in 0..3 {
            fleet.pass().await?;
            let (_, newest) = fleet.newest().await?;
            if newest != first {
                second = Some(newest);
                break;
            }
        }
        let second = second.context("a second runner was placed")?;
        // Meanwhile the first runner's cleanup was cut short.
        set_state(&fleet, first, "uncertain").await?;
        fleet.prepared(second).await?;
        let asked = fleet
            .setup
            .github_registrations
            .asked
            .load(Ordering::SeqCst);

        fleet.pass().await?;
        assert_eq!(
            fleet.commands(second, "start_runner").await?,
            0,
            "no start while a placement on the machine is uncertain"
        );
        assert_eq!(
            fleet
                .setup
                .github_registrations
                .asked
                .load(Ordering::SeqCst),
            asked,
            "no runner is registered with GitHub for a start that can't be issued"
        );
        assert_eq!(placement_state(&fleet, second).await?, "registering");
        assert_eq!(fleet.commands(first, "cleanup").await?, 1);

        fleet.cleaned(first).await?;
        assert_eq!(placement_state(&fleet, first).await?, "cleaned");
        fleet.pass().await?;
        assert_eq!(fleet.commands(second, "start_runner").await?, 1);
        fleet.finish().await
    }
}
