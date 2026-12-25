//! #259: a pass finishes each ended placement once and takes it off the
//! finish queue, so the next pass neither reads nor writes the settled
//! history. Every pass used to finish every ended placement ever made.

use super::*;
use gridops_core::connect_database_path;
use gridops_core::fleet_health::testdata::{self, SeededFleet};

struct Harness {
    app: Reconciler,
    fleet: SeededFleet,
    // Last, so the folder is removed after everything that uses it is dropped.
    _temp: tempfile::TempDir,
}

impl Harness {
    async fn new() -> Result<Self> {
        let directory_temp = tempfile::Builder::new()
            .prefix("gridops-fleet-finish-test-")
            .tempdir()?;
        let directory = directory_temp.path().to_path_buf();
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
            sightings: Arc::default(),
            early: Arc::default(),
            demands: Arc::default(),
            kept_places: Arc::default(),
        };
        Ok(Self {
            app,
            fleet,
            _temp: directory_temp,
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
    use gridops_core::fleet::{
        ids::PlacementId,
        protocol::{
            outcomes::{CommandOutcome, FailureCode},
            primitives::WireTimestamp,
        },
    };
    use serde_json::{Value, json};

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

    // -----------------------------------------------------------------------
    // #331: an uncertain placement whose start was never confirmed is cleaned
    // by placement, on a machine whose agent declared that it can.
    // -----------------------------------------------------------------------

    /// Whether the machine's agent declared, in its handshake, that it
    /// cleans by placement.
    async fn cleans_by_placement(fleet: &Fleet, declared: bool) -> Result<()> {
        sqlx::query("UPDATE fleet_hosts SET cleans_by_placement=? WHERE id=?")
            .bind(declared)
            .bind(HOST)
            .execute(&fleet.setup.app.database)
            .await?;
        Ok(())
    }

    /// The wire form of the placement's newest cleanup.
    async fn cleanup_operation(fleet: &Fleet, placement: PlacementId) -> Result<Value> {
        Ok(serde_json::to_value(
            fleet.command(placement, "cleanup").await?.operation,
        )?)
    }

    /// Brief AC1 to AC3 and AC6 (#331): an uncertain placement whose start
    /// was never confirmed has no runtime object the server knows. On a
    /// machine whose agent does not clean by placement, `finish` issues
    /// nothing for it, and neither logs nor counts a refusal: the older agent
    /// behaves as it does today. Once the agent declares it, `finish` issues
    /// a cleanup by placement, and the agent's `Cleaned` answer, here naming
    /// no runtime object because none existed, settles the placement and
    /// frees its capacity, and the machine takes new work again.
    #[tokio::test]
    async fn an_unconfirmed_start_is_cleaned_by_placement_where_the_agent_can() -> Result<()> {
        let fleet = Fleet::github().await?;
        let (_, placement) = fleet.registered().await?;
        assert_eq!(fleet.commands(placement, "start_runner").await?, 1);
        // The start's answer is lost; the placement went uncertain.
        set_state(&fleet, placement, "uncertain").await?;
        let (logs, _guard) = Logs::capture();

        fleet::tick(&fleet.setup.app).await?;
        assert_eq!(fleet.commands(placement, "cleanup").await?, 0);
        assert_eq!(
            cleanup_warnings(&logs, placement),
            0,
            "nothing is refused for an older agent: {}",
            logs.text()
        );
        assert_eq!(refused(&fleet).await?, 0);

        cleans_by_placement(&fleet, true).await?;
        fleet::tick(&fleet.setup.app).await?;
        assert_eq!(fleet.commands(placement, "cleanup").await?, 1);
        assert_eq!(
            cleanup_operation(&fleet, placement).await?,
            json!({"kind":"cleanup_placement"})
        );

        let now = WireTimestamp::from_millis(now_millis())?;
        let nothing_existed: CommandOutcome = serde_json::from_value(json!({
            "kind":"succeeded","evidence":{"kind":"cleaned",
            "local_absence":{"observed_at":now,"evidence":{"id":uuid::Uuid::new_v4(),"code":"runtime"}},
            "delayed_start_exclusion":{"excluded_at":now,"evidence":{"id":uuid::Uuid::new_v4(),"code":"runtime"}}}
        }))?;
        fleet.answer(placement, "cleanup", nothing_existed).await?;
        assert_eq!(placement_state(&fleet, placement).await?, "cleaned");
        let held: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT state FROM capacity_allocations WHERE placement_id=?",
        )
        .bind(placement.to_string())
        .fetch_all(&fleet.setup.app.database)
        .await?;
        assert_eq!(held, ["released"]);

        let mut replaced = false;
        for _ in 0..3 {
            fleet.pass().await?;
            if fleet.newest().await?.1 != placement {
                replaced = true;
                break;
            }
        }
        assert!(replaced, "the machine takes a new runner");
        fleet.finish().await
    }

    /// #331 made the identity of `Cleaned` optional for the cleanup by
    /// placement only. A plain cleanup, of a confirmed start, answered with a
    /// `Cleaned` that names no runtime object is refused: the server rejects
    /// the result, and nothing is settled or released, so the placement
    /// stays uncertain. The same cleanup answered with its own object is the
    /// proof, and settles it.
    #[tokio::test]
    async fn a_plain_cleanup_answered_without_its_runtime_object_releases_nothing() -> Result<()> {
        let fleet = Fleet::github().await?;
        let (_, placement) = fleet.running().await?;
        cleans_by_placement(&fleet, true).await?;
        set_state(&fleet, placement, "uncertain").await?;
        fleet::tick(&fleet.setup.app).await?;
        assert_eq!(fleet.commands(placement, "cleanup").await?, 1);
        assert_eq!(
            cleanup_operation(&fleet, placement).await?["kind"],
            json!("cleanup")
        );
        let held = || async {
            let states: Vec<String> = sqlx::query_scalar(
                "SELECT DISTINCT state FROM capacity_allocations WHERE placement_id=?",
            )
            .bind(placement.to_string())
            .fetch_all(&fleet.setup.app.database)
            .await?;
            anyhow::Ok(states)
        };

        let now = WireTimestamp::from_millis(now_millis())?;
        let cleaned = |resource: Option<Value>| -> Result<CommandOutcome> {
            let mut absence = json!({"observed_at":now,
                "evidence":{"id":uuid::Uuid::new_v4(),"code":"runtime"}});
            let mut exclusion = json!({"excluded_at":now,
                "evidence":{"id":uuid::Uuid::new_v4(),"code":"runtime"}});
            let mut evidence = json!({"kind":"cleaned"});
            if let Some(resource) = resource {
                absence["resource"] = resource.clone();
                exclusion["resource"] = resource.clone();
                evidence["local_identity"] = resource;
            }
            evidence["local_absence"] = absence;
            evidence["delayed_start_exclusion"] = exclusion;
            Ok(serde_json::from_value(
                json!({"kind":"succeeded","evidence":evidence}),
            )?)
        };

        let refused = fleet.answer(placement, "cleanup", cleaned(None)?).await;
        let Err(error) = refused else {
            anyhow::bail!("a plain cleanup's Cleaned naming nothing was accepted");
        };
        assert!(
            format!("{error:#}").contains("result does not match its command"),
            "{error:#}"
        );
        assert_eq!(placement_state(&fleet, placement).await?, "uncertain");
        let unproven: (Option<i64>, Option<i64>) = sqlx::query_as(
            "SELECT local_absence_proven_at,delayed_starts_excluded_at
               FROM workload_placements WHERE id=?",
        )
        .bind(placement.to_string())
        .fetch_one(&fleet.setup.app.database)
        .await?;
        assert_eq!(unproven, (None, None), "no absence proof");
        let still = held().await?;
        assert!(
            !still.is_empty() && still.iter().all(|state| state != "released"),
            "its capacity is held: {still:?}"
        );

        let object = json!({"kind":"docker","object_id":"gitlab-runner-container"});
        fleet
            .answer(placement, "cleanup", cleaned(Some(object))?)
            .await?;
        assert_eq!(placement_state(&fleet, placement).await?, "cleaned");
        assert_eq!(held().await?, ["released"]);
        fleet.finish().await
    }

    /// Out of scope for #331, and kept: an uncertain placement whose start
    /// was confirmed is still cleaned by the runtime object its start
    /// reported, even where the agent could clean by placement.
    #[tokio::test]
    async fn a_confirmed_start_is_still_cleaned_by_its_runtime_object() -> Result<()> {
        let fleet = Fleet::github().await?;
        let (_, placement) = fleet.running().await?;
        cleans_by_placement(&fleet, true).await?;
        set_state(&fleet, placement, "uncertain").await?;

        fleet::tick(&fleet.setup.app).await?;
        assert_eq!(fleet.commands(placement, "cleanup").await?, 1);
        assert_eq!(
            cleanup_operation(&fleet, placement).await?,
            json!({"kind":"cleanup","expected_resource":{"kind":"docker","object_id":"gitlab-runner-container"}})
        );
        fleet.finish().await
    }

    // -----------------------------------------------------------------------
    // #421: no cleanup while an open job names the placement's runner.
    // -----------------------------------------------------------------------

    /// How a job names the runner that holds it.
    #[derive(Clone, Copy, Debug)]
    enum Names {
        /// By the runner's name, as a `workflow_job` event reports it.
        Name,
        /// Only by GitHub's id of the runner.
        GithubId,
        /// Only by the runner's `current_job_id`.
        CurrentJob,
        /// By the name of another runner.
        Another,
    }

    const JOB: i64 = 4_210_001;

    /// Records a job of `status` that names `runner` the way `names` says.
    async fn job_of(fleet: &Fleet, runner: &str, status: &str, names: Names) -> Result<()> {
        let database = &fleet.setup.app.database;
        let name: String = sqlx::query_scalar("SELECT name FROM runners WHERE id=?")
            .bind(runner)
            .fetch_one(database)
            .await?;
        let now = now_millis();
        sqlx::query(
            "INSERT OR IGNORE INTO repositories (id,installation_id,owner,name,full_name,private,default_branch,html_url,last_synced_at,created_at,updated_at)
             VALUES (10,1,'octo-org','app','octo-org/app',0,'main','https://github.com/octo-org/app',1,1,1)",
        )
        .execute(database)
        .await?;
        sqlx::query(
            "INSERT OR IGNORE INTO workflow_runs (id,repository_id,workflow_name,run_number,event,status,head_sha,html_url,github_created_at,github_updated_at,created_at,updated_at)
             VALUES (100,10,'CI',1,'push','in_progress','a','https://github.com/octo-org/app/actions/runs/100',1,1,1,1)",
        )
        .execute(database)
        .await?;
        let (runner_name, github_id) = match names {
            Names::Name => (Some(name), None),
            Names::GithubId => (None, Some(777_000_i64)),
            Names::CurrentJob => (None, None),
            Names::Another => (Some("some-other-runner".to_owned()), Some(888_000_i64)),
        };
        sqlx::query(
            "INSERT INTO workflow_jobs (id,run_id,name,status,runner_id,runner_name,labels,html_url,created_at,updated_at)
             VALUES (?,100,'test',?,?,?,'[\"self-hosted\"]','https://github.com/octo-org/app/actions/runs/100/job/1',?,?)",
        )
        .bind(JOB)
        .bind(status)
        .bind(github_id)
        .bind(runner_name)
        .bind(now)
        .bind(now)
        .execute(database)
        .await?;
        sqlx::query("UPDATE runners SET github_runner_id=?,current_job_id=? WHERE id=?")
            .bind(matches!(names, Names::GithubId).then_some(777_000_i64))
            .bind(matches!(names, Names::CurrentJob).then_some(JOB))
            .bind(runner)
            .execute(database)
            .await?;
        Ok(())
    }

    async fn end_job(fleet: &Fleet) -> Result<()> {
        sqlx::query("UPDATE workflow_jobs SET status='completed',conclusion='success' WHERE id=?")
            .bind(JOB)
            .execute(&fleet.setup.app.database)
            .await?;
        Ok(())
    }

    /// Nothing was refused, logged or counted for the withheld cleanup, and
    /// the placement still holds what it held.
    async fn nothing_released(
        fleet: &Fleet,
        logs: &Logs,
        placement: PlacementId,
        state: &str,
    ) -> Result<()> {
        assert_eq!(fleet.commands(placement, "cleanup").await?, 0);
        assert_eq!(refused(fleet).await?, 0, "a withheld cleanup is no refusal");
        assert_eq!(cleanup_warnings(logs, placement), 0, "{}", logs.text());
        assert_eq!(placement_state(fleet, placement).await?, state);
        let held: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT state FROM capacity_allocations WHERE placement_id=?",
        )
        .bind(placement.to_string())
        .fetch_all(&fleet.setup.app.database)
        .await?;
        assert!(
            !held.is_empty() && held.iter().all(|state| state != "released"),
            "it keeps its place and budget: {held:?}"
        );
        Ok(())
    }

    /// An uncertain placement of a confirmed start, whose row `finish`
    /// fails: its cleanup (by the runtime object) waits for the job.
    #[tokio::test]
    async fn an_uncertain_runner_that_took_a_job_is_not_cleaned_before_the_job_ends() -> Result<()>
    {
        let fleet = Fleet::github().await?;
        let (runner, placement) = fleet.running().await?;
        set_state(&fleet, placement, "uncertain").await?;
        job_of(&fleet, &runner, "in_progress", Names::Name).await?;
        let (logs, _guard) = Logs::capture();

        for _ in 0..2 {
            fleet::tick(&fleet.setup.app).await?;
            nothing_released(&fleet, &logs, placement, "uncertain").await?;
        }
        let status: String = sqlx::query_scalar("SELECT status FROM runners WHERE id=?")
            .bind(&runner)
            .fetch_one(&fleet.setup.app.database)
            .await?;
        assert_eq!(status, "failed", "its row is failed as before");

        end_job(&fleet).await?;
        fleet::tick(&fleet.setup.app).await?;
        assert_eq!(
            fleet.commands(placement, "cleanup").await?,
            1,
            "after the job"
        );
        fleet.finish().await
    }

    /// The same for an unconfirmed start with no runtime object known: the
    /// cleanup by placement waits for the job as well.
    #[tokio::test]
    async fn an_unconfirmed_start_that_took_a_job_is_not_cleaned_by_placement_before_the_job_ends()
    -> Result<()> {
        let fleet = Fleet::github().await?;
        let (runner, placement) = fleet.registered().await?;
        set_state(&fleet, placement, "uncertain").await?;
        cleans_by_placement(&fleet, true).await?;
        job_of(&fleet, &runner, "in_progress", Names::Name).await?;
        let (logs, _guard) = Logs::capture();

        fleet::tick(&fleet.setup.app).await?;
        nothing_released(&fleet, &logs, placement, "uncertain").await?;

        end_job(&fleet).await?;
        fleet::tick(&fleet.setup.app).await?;
        assert_eq!(fleet.commands(placement, "cleanup").await?, 1);
        assert_eq!(
            cleanup_operation(&fleet, placement).await?,
            json!({"kind":"cleanup_placement"})
        );
        fleet.finish().await
    }

    /// A running placement whose row was failed or deleted (the row's
    /// owner didn't know of the job): `follow` doesn't clean it either.
    /// Every way a job can name the runner holds it; a job of another
    /// runner, a finished job and no job do not.
    #[tokio::test]
    async fn a_running_placement_with_a_failed_row_keeps_its_runner_while_a_job_names_it()
    -> Result<()> {
        for (names, status, holds) in [
            (Names::Name, "in_progress", true),
            (Names::GithubId, "in_progress", true),
            (Names::CurrentJob, "in_progress", true),
            (Names::Name, "queued", true),
            (Names::Another, "in_progress", false),
            (Names::Name, "completed", false),
        ] {
            let fleet = Fleet::github().await?;
            let (runner, placement) = fleet.running().await?;
            job_of(&fleet, &runner, status, names).await?;
            sqlx::query("UPDATE runners SET status='failed' WHERE id=?")
                .bind(&runner)
                .execute(&fleet.setup.app.database)
                .await?;
            let (logs, _guard) = Logs::capture();

            fleet::tick(&fleet.setup.app).await?;
            if holds {
                nothing_released(&fleet, &logs, placement, "running").await?;
                end_job(&fleet).await?;
                fleet::tick(&fleet.setup.app).await?;
                assert_eq!(fleet.commands(placement, "cleanup").await?, 1, "{names:?}");
            } else {
                assert_eq!(
                    fleet.commands(placement, "cleanup").await?,
                    1,
                    "{names:?} {status} holds nothing"
                );
            }
            fleet.finish().await?;
        }
        Ok(())
    }

    /// A runner that has exited (its inspect reported it gone) is cleaned up
    /// at once whatever its job record says, as before #421: a late or lost
    /// `completed` event must not hold a plain pool's place, and a cleanup of
    /// a runner that is gone kills nothing.
    #[tokio::test]
    async fn an_exited_runner_is_cleaned_up_though_its_job_still_shows_open() -> Result<()> {
        let fleet = Fleet::github().await?;
        let (runner, placement) = fleet.running().await?;
        job_of(&fleet, &runner, "in_progress", Names::Name).await?;
        fleet
            .failed(placement, "inspect", FailureCode::ResourceUnavailable, None)
            .await?;
        fleet::tick(&fleet.setup.app).await?;
        assert_eq!(fleet.commands(placement, "cleanup").await?, 1);
        fleet.finish().await
    }

    /// The exemption does not reach a runner that was not reported gone: with
    /// an inspect that reported it gone it is cleaned up even while uncertain
    /// (the placement state the issue is about), and without one it waits.
    #[tokio::test]
    async fn only_a_runner_reported_gone_is_cleaned_up_while_its_job_shows_open() -> Result<()> {
        let fleet = Fleet::github().await?;
        let (runner, placement) = fleet.running().await?;
        job_of(&fleet, &runner, "in_progress", Names::Name).await?;
        set_state(&fleet, placement, "uncertain").await?;
        let (logs, _guard) = Logs::capture();
        fleet::tick(&fleet.setup.app).await?;
        nothing_released(&fleet, &logs, placement, "uncertain").await?;

        fleet
            .failed(placement, "inspect", FailureCode::ResourceUnavailable, None)
            .await?;
        fleet::tick(&fleet.setup.app).await?;
        assert_eq!(fleet.commands(placement, "cleanup").await?, 1);
        fleet.finish().await
    }

    /// While a cleanup is withheld the machine is still asked whether the
    /// runner is there, with a row that has failed and while uncertain: its
    /// "gone" ends the wait although the job's end is never heard.
    #[tokio::test]
    async fn a_withheld_runner_is_inspected_and_cleaned_once_it_is_gone() -> Result<()> {
        for state in ["running", "uncertain"] {
            let fleet = Fleet::github().await?;
            let (runner, placement) = fleet.running().await?;
            job_of(&fleet, &runner, "in_progress", Names::Name).await?;
            sqlx::query("UPDATE runners SET status='failed' WHERE id=?")
                .bind(&runner)
                .execute(&fleet.setup.app.database)
                .await?;
            set_state(&fleet, placement, state).await?;
            // The start's own pass has asked already; asked again within the
            // same 30 seconds, it is a duplicate.
            sqlx::query("DELETE FROM host_commands WHERE placement_id=? AND kind='inspect'")
                .bind(placement.to_string())
                .execute(&fleet.setup.app.database)
                .await?;
            fleet::tick(&fleet.setup.app).await?;
            assert_eq!(fleet.commands(placement, "cleanup").await?, 0, "{state}");
            assert_eq!(fleet.commands(placement, "inspect").await?, 1, "{state}");
            assert_eq!(placement_state(&fleet, placement).await?, state);
            fleet
                .failed(placement, "inspect", FailureCode::ResourceUnavailable, None)
                .await?;
            fleet::tick(&fleet.setup.app).await?;
            assert_eq!(fleet.commands(placement, "cleanup").await?, 1, "{state}");
            fleet.finish().await?;
        }
        Ok(())
    }

    /// Nothing is asked of a machine that is away or has a new epoch while a
    /// cleanup is withheld, so nothing is refused, logged or counted.
    #[tokio::test]
    async fn a_withheld_runner_on_a_machine_that_cant_be_asked_is_left_alone() -> Result<()> {
        for away in [
            "UPDATE fleet_hosts SET authority_expires_at=1",
            "UPDATE fleet_hosts SET epoch=epoch+1",
        ] {
            for state in ["running", "uncertain"] {
                let fleet = Fleet::github().await?;
                let (runner, placement) = fleet.running().await?;
                job_of(&fleet, &runner, "in_progress", Names::Name).await?;
                let database = &fleet.setup.app.database;
                sqlx::query("UPDATE runners SET status='failed' WHERE id=?")
                    .bind(&runner)
                    .execute(database)
                    .await?;
                set_state(&fleet, placement, state).await?;
                sqlx::query(away).execute(database).await?;
                let (logs, _guard) = Logs::capture();
                let before = fleet.commands(placement, "inspect").await?;
                fleet::tick(&fleet.setup.app).await?;
                nothing_released(&fleet, &logs, placement, state).await?;
                assert_eq!(fleet.commands(placement, "inspect").await?, before);
                fleet.finish().await?;
            }
        }
        Ok(())
    }

    /// Somebody who deletes a busy runner wants it stopped: the
    /// API's `Runner deleted` event, marked `ordered`, lets its cleanup
    /// through. A runner the API removed while pausing or scaling its pool has
    /// the event without the mark, one the reconciler removed has none, and
    /// both keep their job.
    #[tokio::test]
    async fn only_an_ordered_delete_stops_a_runner_that_has_a_job() -> Result<()> {
        for (event, metadata, stops) in [
            ("Runner deleted", r#"{"ordered":true}"#, true),
            ("Runner deleted", r#"{"ordered":false}"#, false),
            ("Runner deleted", r#"{"githubCleanup":"complete"}"#, false),
            ("Runner started", r#"{"ordered":true}"#, false),
        ] {
            let fleet = Fleet::github().await?;
            let (runner, placement) = fleet.running().await?;
            job_of(&fleet, &runner, "in_progress", Names::Name).await?;
            let database = &fleet.setup.app.database;
            sqlx::query("UPDATE runners SET status='deleted',busy=0,deleted_at=1 WHERE id=?")
                .bind(&runner)
                .execute(database)
                .await?;
            sqlx::query(
                "INSERT INTO runner_events (id,runner_id,pool_id,level,event,message,metadata,created_at)
                 SELECT 'told',id,pool_id,'info',?,'x',?,1 FROM runners WHERE id=?",
            )
            .bind(event)
            .bind(metadata)
            .bind(&runner)
            .execute(database)
            .await?;
            fleet::tick(&fleet.setup.app).await?;
            assert_eq!(
                fleet.commands(placement, "cleanup").await?,
                i64::from(stops),
                "{event} {metadata}"
            );
            fleet.finish().await?;
        }
        Ok(())
    }

    /// The pass works from a list it read earlier: a placement that was
    /// cleaned since gets no second cleanup.
    #[tokio::test]
    async fn a_placement_cleaned_since_the_pass_listed_it_is_left_alone() -> Result<()> {
        let fleet = Fleet::github().await?;
        let (runner, placement) = fleet.running().await?;
        sqlx::query("UPDATE runners SET status='failed' WHERE id=?")
            .bind(&runner)
            .execute(&fleet.setup.app.database)
            .await?;
        let listed =
            gridops_core::fleet::placement::placements(&fleet.setup.app.database, &["running"])
                .await?;
        assert_eq!(listed.len(), 1);
        set_state(&fleet, placement, "cleaned").await?;
        fleet::follow(&fleet.setup.app, &listed[0]).await?;
        assert_eq!(fleet.commands(placement, "cleanup").await?, 0);
        fleet.finish().await
    }

    /// The command itself, called as a worker other than the pass would
    /// call it: withheld while a job names the runner, whatever the
    /// machine's authority (nothing is asked of it, so nothing is refused or
    /// counted), and issued, with the key it was withheld under, once the job
    /// has ended.
    #[tokio::test]
    async fn issue_command_withholds_a_cleanup_while_a_job_names_the_runner() -> Result<()> {
        use gridops_core::fleet::{
            placement::{self, IssueRefusal, IssuedCommand},
            protocol::agent::AgentOperation,
        };
        let fleet = Fleet::github().await?;
        let (runner, placement) = fleet.registered().await?;
        set_state(&fleet, placement, "uncertain").await?;
        cleans_by_placement(&fleet, true).await?;
        job_of(&fleet, &runner, "in_progress", Names::Name).await?;
        let database = &fleet.setup.app.database;
        let key = "cleanup:direct";

        for expires in [Some(now_millis() + 90_000), None] {
            authority(&fleet, expires).await?;
            let answer = placement::issue_command(
                database,
                placement,
                AgentOperation::CleanupPlacement,
                key,
                55_000,
            )
            .await?;
            assert_eq!(answer, IssuedCommand::Withheld, "authority {expires:?}");
        }
        assert_eq!(refused(&fleet).await?, 0);
        assert_eq!(fleet.commands(placement, "cleanup").await?, 0);

        // Without the job, the same call is refused for want of authority as
        // before, and issued once the machine has it.
        end_job(&fleet).await?;
        let answer = placement::issue_command(
            database,
            placement,
            AgentOperation::CleanupPlacement,
            key,
            55_000,
        )
        .await?;
        assert_eq!(answer, IssuedCommand::Refused(IssueRefusal::NoAuthority));
        authority(&fleet, Some(now_millis() + 90_000)).await?;
        let answer = placement::issue_command(
            database,
            placement,
            AgentOperation::CleanupPlacement,
            key,
            55_000,
        )
        .await?;
        assert!(answer.issued().is_some(), "{answer:?}");
        fleet.finish().await
    }

    /// Unchanged: an unconfirmed runner with no job is cleaned up, with the
    /// runtime object or by placement, as today.
    #[tokio::test]
    async fn an_unconfirmed_runner_without_a_job_is_still_cleaned_up() -> Result<()> {
        let fleet = Fleet::github().await?;
        let (_, confirmed) = fleet.running().await?;
        set_state(&fleet, confirmed, "uncertain").await?;
        fleet::tick(&fleet.setup.app).await?;
        assert_eq!(fleet.commands(confirmed, "cleanup").await?, 1);
        fleet.finish().await?;

        let fleet = Fleet::github().await?;
        let (_, unconfirmed) = fleet.registered().await?;
        set_state(&fleet, unconfirmed, "uncertain").await?;
        cleans_by_placement(&fleet, true).await?;
        fleet::tick(&fleet.setup.app).await?;
        assert_eq!(fleet.commands(unconfirmed, "cleanup").await?, 1);
        fleet.finish().await
    }
}

// ---------------------------------------------------------------------------
// #422: a `running` placement lost with its machine. Only an administrator's
// repair settles it; a pass never does, and after the repair a pass retires
// the runner row and starts nothing in its place.
// ---------------------------------------------------------------------------

mod lost_running {
    use super::*;
    use gridops_core::fleet::{
        Principal,
        ids::{HostId, PlacementId},
        registry::RegistryService,
    };

    const ADMIN: &str = "lost-running-admin";

    impl Harness {
        /// A started, `running` placement on the seeded machine, charged
        /// against its budget, with `runner` as its runner row's status.
        /// Answers the runner id and the placement id.
        async fn lost_placement(&self, runner: &str) -> Result<(String, PlacementId)> {
            let workload = self.placement("running", runner).await?;
            let (placement, domain): (String, String) = sqlx::query_as(
                "SELECT p.id,d.id FROM workload_placements p
                   JOIN host_resource_domains d ON d.host_id=p.host_id AND d.parent_domain_id IS NULL
                  WHERE p.workload_id=?",
            )
            .bind(&workload)
            .fetch_one(&self.app.database)
            .await?;
            let host = &self.fleet.hosts[0];
            sqlx::query(
                "INSERT INTO capacity_allocations (id,placement_id,host_id,backend_id,host_epoch,domain_id,policy_revision,state,cpu_millis,memory_mib,disk_bytes,created_at,updated_at)
                 VALUES (?,?,?,?,1,?,1,'committed',2000,4096,0,1,1)",
            )
            .bind(uuid::Uuid::new_v4().to_string())
            .bind(&placement)
            .bind(&host.id)
            .bind(&host.backend_id)
            .bind(&domain)
            .execute(&self.app.database)
            .await?;
            sqlx::query(
                "INSERT INTO users (id,github_id,login,role,access_token,last_login_at,created_at,updated_at)
                 VALUES (?,4220,'lost-running-admin','admin','',1,1,1) ON CONFLICT DO NOTHING",
            )
            .bind(ADMIN)
            .execute(&self.app.database)
            .await?;
            Ok((workload, PlacementId::try_new(placement.parse()?)?))
        }

        async fn host_silent_for(&self, millis: i64) -> Result<()> {
            sqlx::query("UPDATE fleet_hosts SET last_heartbeat_at=? WHERE id=?")
                .bind(now_millis() - millis)
                .bind(&self.fleet.hosts[0].id)
                .execute(&self.app.database)
                .await?;
            Ok(())
        }

        async fn scalar(&self, sql: &str) -> Result<i64> {
            Ok(sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
                .fetch_one(&self.app.database)
                .await?)
        }

        async fn placement_state(&self, placement: PlacementId) -> Result<String> {
            Ok(
                sqlx::query_scalar("SELECT state FROM workload_placements WHERE id=?")
                    .bind(placement.to_string())
                    .fetch_one(&self.app.database)
                    .await?,
            )
        }

        async fn repair(&self, placement: PlacementId) -> Result<Vec<PlacementId>> {
            let host: HostId = self.fleet.hosts[0].id.parse()?;
            Ok(
                RegistryService::new(self.app.database.clone(), self.app.vault.clone())
                    .repair_unconfirmed(
                        &Principal::AuthenticatedUser {
                            user_id: ADMIN.to_owned(),
                        },
                        host,
                        &[placement],
                    )
                    .await?,
            )
        }
    }

    const HELD: &str = "SELECT COUNT(*) FROM capacity_allocations WHERE state!='released'";
    const CLEANUPS: &str =
        "SELECT COUNT(*) FROM host_commands WHERE kind IN ('cleanup','cleanup_placement')";

    /// Nothing but an administrator settles it: passes over a machine that
    /// has been silent for an hour, and over one recovered into a new epoch,
    /// release nothing and send no cleanup, addressed by the placement or
    /// otherwise.
    #[tokio::test]
    async fn passes_over_a_lost_machine_release_nothing_and_send_no_cleanup() -> Result<()> {
        for recovered in [false, true] {
            let h = Harness::new().await?;
            let (workload, placement) = h.lost_placement("online").await?;
            if recovered {
                h.host_silent_for(1_000).await?;
                sqlx::query("UPDATE fleet_hosts SET epoch=2 WHERE id=?")
                    .bind(&h.fleet.hosts[0].id)
                    .execute(&h.app.database)
                    .await?;
            } else {
                h.host_silent_for(3_600_000).await?;
            }
            for _ in 0..3 {
                fleet::tick(&h.app).await?;
            }
            assert_eq!(h.placement_state(placement).await?, "running");
            assert_eq!(h.scalar(HELD).await?, 1, "the budget stays held");
            assert_eq!(h.scalar(CLEANUPS).await?, 0, "no cleanup of any kind");
            assert_eq!(
                h.scalar(
                    "SELECT COUNT(*) FROM workload_placements WHERE local_absence_proven_at IS NOT NULL"
                )
                .await?,
                0
            );
            assert_eq!(h.runner(&workload).await?.0, "online");
            assert_eq!(
                h.scalar("SELECT COUNT(*) FROM fleet_events WHERE kind='placement_failed'")
                    .await?,
                0
            );
            h.finish().await?;
        }
        Ok(())
    }

    /// After the repair the next pass retires the runner row, which removes
    /// its GitHub registration through the row's usual cleanup, and starts no
    /// replacement: the failure is an administrator's release, not a start
    /// that failed. Whether the runner row was `online` or still `starting`
    /// (its start succeeded, but no pass had marked it online yet).
    #[tokio::test]
    async fn a_repaired_lost_runner_is_retired_and_no_replacement_is_started() -> Result<()> {
        for status in ["online", "starting", "busy"] {
            let h = Harness::new().await?;
            let (workload, placement) = h.lost_placement(status).await?;
            h.host_silent_for(3_600_000).await?;
            let intents = h.scalar("SELECT COUNT(*) FROM workload_intents").await?;
            let runners = h.scalar("SELECT COUNT(*) FROM runners").await?;

            assert_eq!(h.repair(placement).await?, [placement]);
            assert_eq!(h.placement_state(placement).await?, "failed");
            assert_eq!(h.scalar(HELD).await?, 0, "{status}: the budget is free");

            fleet::tick(&h.app).await?;
            fleet::tick(&h.app).await?;

            assert_eq!(h.runner(&workload).await?.0, "failed", "{status}");
            assert_eq!(
                h.scalar("SELECT COUNT(*) FROM workload_intents").await?,
                intents,
                "{status}: no replacement was placed"
            );
            assert_eq!(h.scalar("SELECT COUNT(*) FROM runners").await?, runners);
            assert_eq!(
                h.scalar("SELECT COUNT(*) FROM fleet_events WHERE kind='placement_retried'")
                    .await?,
                0
            );
            assert_eq!(h.scalar(CLEANUPS).await?, 0, "{status}: and no cleanup");
            assert!(
                h.queued_states().await?.is_empty(),
                "{status}: the failed placement has left the finish queue"
            );
            h.finish().await?;
        }
        Ok(())
    }
}

async fn plan(database: &sqlx::SqlitePool, statement: &str) -> Result<Vec<String>> {
    Ok(sqlx::query(sqlx::AssertSqlSafe(format!(
        "EXPLAIN QUERY PLAN {statement}"
    )))
    .fetch_all(database)
    .await?
    .iter()
    .map(|row| sqlx::Row::get(row, "detail"))
    .collect())
}

/// An hour after its last write, the output of an ended placement is closed;
/// every other stream stays open.
#[tokio::test]
async fn only_the_old_output_of_an_ended_placement_is_closed() -> Result<()> {
    let h = Harness::new().await?;
    let (old, recent) = (now_millis() - 7_200_000, now_millis());
    // (stream, its placement's state, last written)
    let mut streams = Vec::new();
    for state in ["stopped", "cleaned", "failed", "running", "draining"] {
        streams.push((format!("old-{state}"), Some(state), old));
    }
    streams.push(("recent-stopped".to_owned(), Some("stopped"), recent));
    streams.push(("old-without-placement".to_owned(), None, old));
    for (stream, state, written) in &streams {
        sqlx::query(
            "INSERT INTO log_streams (id,source,path,complete,created_at,updated_at)
             VALUES (?1,'runner',?1,0,?2,?2)",
        )
        .bind(stream)
        .bind(written)
        .execute(&h.app.database)
        .await?;
        let Some(state) = state else { continue };
        let runner = h.placement(state, "offline").await?;
        sqlx::query(
            "INSERT INTO fleet_output_streams (placement_id,log_stream_id)
             SELECT id,? FROM workload_placements WHERE runner_id IS NULL AND workload_id=?",
        )
        .bind(stream)
        .bind(&runner)
        .execute(&h.app.database)
        .await?;
    }

    cleanup_retention(&h.app).await?;

    let closed: Vec<String> =
        sqlx::query_scalar("SELECT id FROM log_streams WHERE complete=1 ORDER BY id")
            .fetch_all(&h.app.database)
            .await?;
    assert_eq!(closed, ["old-cleaned", "old-failed", "old-stopped"]);
    Ok(())
}

/// Few streams are open and most placements have ended: the cleanup starts
/// from the open streams, not from the placement history.
#[tokio::test]
async fn closing_abandoned_output_starts_from_the_open_streams() -> Result<()> {
    let h = Harness::new().await?;
    let plan = plan(&h.app.database, CLOSE_ABANDONED_OUTPUT).await?;
    assert!(
        plan.iter()
            .any(|step| step.contains("INDEX log_streams_incomplete_idx (updated_at<?)")),
        "{plan:?}"
    );
    assert!(
        !plan
            .iter()
            .any(|step| step.starts_with("LIST SUBQUERY") || step.starts_with("SCAN ")),
        "{plan:?}"
    );
    Ok(())
}

#[tokio::test]
async fn the_reconcilers_runner_lists_read_only_live_runners() -> Result<()> {
    let h = Harness::new().await?;
    for (statement, index) in [
        (POOL_RUNNERS, "INDEX runners_live_pool_idx (pool_id=?)"),
        (LIVE_RUNNER_IDS, "INDEX runners_live_pool_idx"),
    ] {
        let plan = plan(&h.app.database, statement).await?;
        assert!(
            plan.iter().any(|step| step.contains(index)),
            "{statement}: {plan:?}"
        );
    }
    Ok(())
}
