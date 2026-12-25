//! Early rounds (#426): a place that comes free gets its next runner between two
//! passes, by the same rules and in the same order as in a pass, and nothing is
//! removed for it.
//!
//! The real end worker's tick and the real round, on the fleet machine of
//! `gitlab_lifecycle_tests::Fleet` and a real database file. The tests play the
//! machine's agent. The burst of twelve endings is in `fast_refill_tests`.

use super::*;
use early_pass::{EarlyPass, ROUND_GAP, bundled};
use fast_refill_tests::{full_machine_unanswered, gone, job_ended, passes, tick};
use gitlab_lifecycle_tests::{Fleet, HOST};
use gridops_core::fleet::PlacementId;
use per_run_runner_tests::{
    LABEL, REPOSITORIES, job, later, per_run, pool, run, seen_listening, sql, switch,
    two_pools::two_pools,
};
use start_tests::PASS_LIMIT;
use std::sync::atomic::AtomicUsize;

#[path = "early_pass_tests/open_requests.rs"]
mod open_requests;

fn database(fleet: &Fleet) -> &SqlitePool {
    &fleet.setup.app.database
}

async fn number(fleet: &Fleet, sql: &str) -> Result<i64> {
    Ok(sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
        .fetch_one(database(fleet))
        .await?)
}

/// `pool-gh` with `running` plain runners up on its machine and at most `max`. It
/// keeps none, scales on the jobs for [`LABEL`], and serves runs in order.
async fn fleet_with(running: i64, max: i64) -> Result<(Fleet, Vec<(String, PlacementId)>)> {
    let fleet = Fleet::github_autoscaling(&format!(
        "{REPOSITORIES} UPDATE runner_pools SET min_count={running},desired_count={running},max_count={max} WHERE id='pool-gh';"
    ))
    .await?;
    let mut runners = Vec::new();
    for _ in 0..running {
        runners.push(fleet.running().await?);
    }
    sql(
        database(&fleet),
        "UPDATE runner_pools SET min_count=0 WHERE id='pool-gh';
         UPDATE fleet_hosts SET max_pending_prepares=5",
    )
    .await?;
    switch(database(&fleet), true).await?;
    Ok((fleet, runners))
}

/// How many runners of 1000 the machine has room for.
async fn room(fleet: &Fleet, runners: i64) -> Result<()> {
    let cpu = runners * 1_000 + 500;
    sql(
        database(fleet),
        &format!("UPDATE host_resource_domains SET cpu_millis={cpu} WHERE host_id='{HOST}'"),
    )
    .await
}

/// A plain job that has waited `minutes` for `label`, in a run of its own.
async fn plain_job(fleet: &Fleet, id: i64, minutes: i64, label: &str) -> Result<()> {
    let run = run(id, "pull_request", "topic") + &job(id * 10, id, minutes, label);
    sql(database(fleet), &run).await
}

/// Run `id`, one job of which has waited `minutes` for its own runner.
async fn waiting_run(fleet: &Fleet, id: i64, minutes: i64) -> Result<()> {
    plain_job(fleet, id, minutes, &per_run(id)).await
}

/// `runner` finishes `job`, its machine says that it is gone and cleans it, all
/// seen by the end worker alone.
async fn ends(fleet: &Fleet, runner: &(String, PlacementId), job: i64) -> Result<()> {
    let now = now_millis();
    fleet.fresh().await?;
    job_ended(fleet, &runner.0, job).await?;
    tick(fleet, now + 1_000).await?;
    gone(fleet, runner.1).await?;
    tick(fleet, now + 2_000).await?;
    fleet.cleaned(runner.1).await?;
    tick(fleet, now + 3_000).await
}

/// Whether the round was woken since it was last asked.
pub(super) fn woken(app: &Reconciler) -> bool {
    let wake = std::pin::pin!(app.early.wakes.notified());
    wake.enable()
}

async fn round(fleet: &Fleet) -> Result<()> {
    fleet.fresh().await?;
    tokio::time::timeout(PASS_LIMIT, early_pass::round(&fleet.setup.app)).await?
}

/// The runners of `pool-gh` its machine has taken so far, in order: the run each
/// is for, or `None` for a plain one.
async fn placed(fleet: &Fleet) -> Result<Vec<Option<i64>>> {
    Ok(sqlx::query_scalar(
        "SELECT r.target_run_id FROM workload_placements p JOIN runners r ON r.id=p.workload_id
          WHERE r.pool_id='pool-gh' ORDER BY p.created_at,p.rowid",
    )
    .fetch_all(database(fleet))
    .await?)
}

/// How many start requests each pool has: those placed, and those that wait.
async fn requests(fleet: &Fleet, pool: &str) -> Result<(i64, i64)> {
    Ok(sqlx::query_as(
        "SELECT COALESCE(SUM(status='admitted'),0),COALESCE(SUM(status='queued'),0) FROM workload_intents WHERE pool_id=?",
    )
    .bind(pool)
    .fetch_one(database(fleet))
    .await?)
}

/// What the manager and GitHub were asked so far.
fn calls(fleet: &Fleet) -> Vec<usize> {
    let (manager, github) = (&fleet.setup.manager, &fleet.setup.github_registrations);
    let length = |list: &std::sync::Mutex<Vec<String>>| {
        list.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    };
    vec![
        manager.list_queries().len(),
        manager.removed().len(),
        manager.other_requests().len(),
        manager.admissions("docker").len() + manager.admissions("tart").len(),
        manager.bodies().len(),
        length(&github.runners_asked),
        length(&fleet.setup.github_removals),
        usize::try_from(github.asked.load(Ordering::SeqCst)).unwrap_or(usize::MAX),
    ]
}

/// Every runner row, and what the pool wants: what a removal would change.
async fn runners_and_wishes(fleet: &Fleet) -> Result<Vec<(String, String, i64)>> {
    Ok(sqlx::query_as(
        "SELECT id,status||COALESCE(deleted_at,''),updated_at FROM runners
          UNION ALL SELECT id,'desired',desired_count FROM runner_pools
          UNION ALL SELECT 'capacity samples','',COUNT(*) FROM capacity_samples ORDER BY 1",
    )
    .fetch_all(database(fleet))
    .await?)
}

async fn removed(fleet: &Fleet, runner: &str) -> Result<bool> {
    Ok(
        sqlx::query_scalar("SELECT deleted_at IS NOT NULL FROM runners WHERE id=?")
            .bind(runner)
            .fetch_one(database(fleet))
            .await?,
    )
}

/// Runner `id` of `pool` on the built-in host, idle for forty minutes, as the
/// manager lists it.
async fn host_runner(fleet: &Fleet, pool: &str, id: &str, repository: &str) -> Result<()> {
    let then = now_millis() - 40 * 60_000;
    sql(
        database(fleet),
        &format!(
            "INSERT INTO runners (id,pool_id,name,status,busy,provider,container_id,github_runner_id,target_repository_id,configuration_version,registered_at,created_at,updated_at)
               VALUES ('{id}','{pool}','{id}','online',0,'docker','ctr-{id}',9001,{repository},99,{then},{then},{then})"
        ),
    )
    .await?;
    fleet
        .setup
        .manager
        .running
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push(json!({
            "id": format!("ctr-{id}"), "state": "running", "provider": "docker",
            "labels": { "io.gridops.managed": "true", "io.gridops.runner-id": id },
        }));
    Ok(())
}

// ---------------------------------------------------------------------------
// The replacement
// ---------------------------------------------------------------------------

/// The issue's case: a runner ends, no request is queued and a job waits. The end
/// worker wakes the round, which asks for the replacement and places it. No pass
/// runs, and GitHub is asked for one registration, once the runner is prepared.
#[tokio::test]
async fn a_finished_runners_replacement_is_placed_without_a_pass() -> Result<()> {
    let (fleet, runners) = fleet_with(1, 1).await?;
    let app = &fleet.setup.app;
    plain_job(&fleet, 200, 1, LABEL).await?;
    let passes_before = passes(&fleet).await?;
    assert!(!woken(app), "nothing has ended yet");

    ends(&fleet, &runners[0], 1).await?;
    assert_eq!(requests(&fleet, "pool-gh").await?, (1, 0), "the setup");
    let woke = woken(app);
    // As the API leaves the pool when the job's webhook raises it.
    sql(
        database(&fleet),
        "UPDATE runner_pools SET state='scaling' WHERE id='pool-gh'",
    )
    .await?;
    let before = calls(&fleet);
    round(&fleet).await?;
    assert_eq!(
        requests(&fleet, "pool-gh").await?,
        (2, 0),
        "(placed, waiting) after the round"
    );
    assert!(woke, "the freed place woke the round");
    assert_eq!(calls(&fleet), before, "the round asks nobody");
    let state: String = sqlx::query_scalar("SELECT state FROM runner_pools WHERE id='pool-gh'")
        .fetch_one(database(&fleet))
        .await?;
    assert_eq!(state, "active", "the pool's state right after the round");

    let (_, placement) = fleet.newest().await?;
    fleet.prepared(placement).await?;
    fleet::start_prepared(app).await?;
    let mut registered = before;
    registered[7] += 1;
    assert_eq!(calls(&fleet), registered, "one registration");
    round(&fleet).await?;
    assert_eq!(requests(&fleet, "pool-gh").await?, (2, 0), "one is enough");
    assert_eq!(passes(&fleet).await?, passes_before, "no pass ran");
    let events = "SELECT COUNT(*) FROM runner_events WHERE pool_id='pool-gh' AND event='Pool reconciled' AND metadata LIKE '%\"provisioned\":1%'";
    assert_eq!(
        number(&fleet, events).await?,
        2,
        "one event for each runner"
    );
    fleet.finish().await
}

/// What a round has read of a pool's demand is not left for the pass after it.
#[tokio::test]
async fn a_round_leaves_no_demand_behind() -> Result<()> {
    let (fleet, _) = fleet_with(0, 5).await?;
    let app = &fleet.setup.app;
    plain_job(&fleet, 200, 1, LABEL).await?;
    round(&fleet).await?;
    // Nothing more to start, so nothing but the round itself forgets it.
    round(&fleet).await?;
    let before = app.demands.reads_of("pool-gh");
    assert!(before > 0, "the round reads the pool's demand");
    app.demands
        .of(&app.database, "pool-gh", 1, &app.sightings.last_shown())
        .await?;
    assert_eq!(app.demands.reads_of("pool-gh"), before + 1, "read again");
    fleet.finish().await
}

// ---------------------------------------------------------------------------
// Nothing is removed, and nobody is asked
// ---------------------------------------------------------------------------

/// Every rule that removes a runner or lowers the pool holds at once: a failed
/// row, an idle runner on the built-in host that is off, a start that was lost, an
/// outdated runner, more runners than wanted, and the idle timeout. A round
/// touches nothing and asks nobody. It leaves the end of a Tart start and the
/// capacity sample to the pass, which then removes them all.
#[tokio::test]
async fn a_round_removes_nothing_where_a_pass_removes_everything() -> Result<()> {
    let (fleet, runners) = fleet_with(1, 5).await?;
    let app = &fleet.setup.app;
    let then = now_millis() - 40 * 60_000;
    later(database(&fleet), 40).await?;
    host_runner(&fleet, "pool-gh", "host-idle", "NULL").await?;
    sql(
        database(&fleet),
        &format!(
            "UPDATE settings SET value='false' WHERE key='{}'; DELETE FROM capacity_samples;
             UPDATE runner_pools SET configuration_version=configuration_version+1,idle_timeout_minutes=30 WHERE id='pool-gh';
             INSERT INTO runners (id,pool_id,name,status,busy,target_run_id,configuration_version,created_at,updated_at)
               VALUES ('failed','pool-gh','failed','failed',0,NULL,99,{then},{then}),
                      ('lost','pool-gh','lost','starting',0,50,99,{then},{then});",
            gridops_core::builtin_host::SETTING_KEY
        ),
    )
    .await?;
    plain_job(&fleet, 300, 1, "nobody-serves-this").await?;
    let mut claim = app.tart.claim().context("the Tart lane is free")?;
    claim.start("pool-gh", "none");
    claim.finish(tart_lane::Finished::Provisioned);
    let (before, asked) = (runners_and_wishes(&fleet).await?, calls(&fleet));

    round(&fleet).await?;
    assert_eq!(runners_and_wishes(&fleet).await?, before);
    assert_eq!(calls(&fleet), asked);
    assert!(
        app.tart.take_finished("pool-gh").is_some(),
        "the end of the Tart start is the pass's to record"
    );

    fleet.pass().await?;
    for runner in ["failed", "host-idle", "lost", &runners[0].0] {
        assert!(removed(&fleet, runner).await?, "{runner} after a pass");
    }
    for (what, count) in [
        ("desired_count FROM runner_pools WHERE id='pool-gh'", 0),
        ("COUNT(*) FROM capacity_samples WHERE pool_id='pool-gh'", 1),
    ] {
        assert_eq!(number(&fleet, &format!("SELECT {what}")).await?, count);
    }
    fleet.finish().await
}

/// An idle machine runner gives way to work that waits in a pass, not in a round.
#[tokio::test]
async fn a_round_evicts_no_idle_runner_for_a_request_that_waits() -> Result<()> {
    let (fleet, runner, _) = full_machine_unanswered().await?;
    sql(
        database(&fleet),
        "UPDATE runners SET ci_platform='gitlab';
         UPDATE runner_pools SET autoscaling_enabled=1 WHERE id='pool-gh'",
    )
    .await?;
    plain_job(&fleet, 300, 1, "nobody-serves-this").await?;
    later(database(&fleet), 5).await?;
    round(&fleet).await?;
    assert!(!removed(&fleet, &runner).await?, "after the round");
    fleet.pass().await?;
    assert!(removed(&fleet, &runner).await?, "after a pass");
    fleet.finish().await
}

/// A full pool of repositories gives up a runner parked on one without work for one
/// that has a job, in a pass, not in a round.
#[tokio::test]
async fn a_round_rebalances_no_repository() -> Result<()> {
    let (fleet, _) = fleet_with(0, 1).await?;
    sql(
        database(&fleet),
        "UPDATE runner_pools SET scope='repository',repository_id=10,desired_count=1 WHERE id='pool-gh';
         INSERT INTO runner_pool_repositories (pool_id,repository_id,created_at) VALUES ('pool-gh',10,1),('pool-gh',11,2)",
    )
    .await?;
    host_runner(&fleet, "pool-gh", "parked", "10").await?;
    plain_job(&fleet, 300, 1, LABEL).await?;
    sql(
        database(&fleet),
        "UPDATE workflow_runs SET repository_id=11 WHERE id=300",
    )
    .await?;
    round(&fleet).await?;
    assert!(!removed(&fleet, "parked").await?, "after the round");
    fleet.pass().await?;
    assert!(removed(&fleet, "parked").await?, "after a pass");
    fleet.finish().await
}

/// A pool full of a warm runner gives it up for a waiting run only in a pass, and
/// GitHub is asked about it only there. The same goes for `make_way`, the other
/// way to give one up.
#[tokio::test]
async fn a_round_gives_up_no_warm_runner_for_a_run() -> Result<()> {
    let (fleet, runners) = fleet_with(1, 1).await?;
    let app = &fleet.setup.app;
    later(database(&fleet), 5).await?;
    seen_listening(&fleet.setup).await?;
    waiting_run(&fleet, 100, 1).await?;
    let asked = calls(&fleet);
    round(&fleet).await?;
    assert_eq!(calls(&fleet), asked, "the round asks nobody");
    assert!(!removed(&fleet, &runners[0].0).await?, "after the round");
    assert_eq!(requests(&fleet, "pool-gh").await?, (1, 0));

    let pool = load_pool(&app.database, "pool-gh").await?.context("pool")?;
    let demand = gridops_core::pool_demand(
        &app.database,
        "pool-gh",
        1,
        now_millis() - 120_000,
        &app.sightings.last_shown(),
    )
    .await?;
    let [RunnerPurpose::Run(run)] = demand.wanted.as_slice() else {
        bail!("the pool wants {:?}", demand.wanted);
    };
    for kind in [PassKind::Early, PassKind::Normal] {
        fleet.fresh().await?;
        let mut starting = per_run::Starting::new(&demand, kind, false, 1, 0);
        let room = per_run::Room::Anywhere;
        let view = ManagerView::default();
        let made = per_run::make_way(app, &view, &pool, Some(run), room, &mut starting).await?;
        assert!(!made, "{kind:?}: its machine has not proved it gone");
        assert_eq!(
            removed(&fleet, &runners[0].0).await?,
            kind == PassKind::Normal,
            "{kind:?}"
        );
    }
    fleet.finish().await
}

/// The same, where a whole pass gives the warm runner up.
#[tokio::test]
async fn a_pass_after_the_round_gives_up_the_warm_runner() -> Result<()> {
    let (fleet, runners) = fleet_with(1, 1).await?;
    later(database(&fleet), 5).await?;
    seen_listening(&fleet.setup).await?;
    waiting_run(&fleet, 100, 1).await?;
    round(&fleet).await?;
    assert!(!removed(&fleet, &runners[0].0).await?, "after the round");
    fleet.pass().await?;
    assert!(removed(&fleet, &runners[0].0).await?, "after a pass");
    fleet.finish().await
}

/// GitHub is asked about a runner that stays for an older queued job while a run
/// waits, by a pass and not by a round.
#[tokio::test]
async fn a_round_looks_at_no_runner_at_github() -> Result<()> {
    let (fleet, _) = fleet_with(1, 1).await?;
    later(database(&fleet), 5).await?;
    seen_listening(&fleet.setup).await?;
    plain_job(&fleet, 200, 5, LABEL).await?;
    waiting_run(&fleet, 100, 6).await?;
    let asked = calls(&fleet);
    round(&fleet).await?;
    assert_eq!(calls(&fleet), asked, "the round asks nobody");
    fleet.pass().await?;
    assert!(calls(&fleet)[5] > asked[5], "a pass asks GitHub");
    fleet.finish().await
}

/// Even a pool that reaches the built-in host, which a round never visits, loses no
/// runner to an early start the host has no room for.
#[tokio::test]
async fn an_early_start_a_full_host_refuses_costs_no_runner() -> Result<()> {
    for kind in [PassKind::Early, PassKind::Normal] {
        let (fleet, _) = fleet_with(0, 1).await?;
        let app = &fleet.setup.app;
        sql(
            database(&fleet),
            &format!(
                "{} UPDATE runner_pools SET scope='repository',repository_id=10 WHERE id='ci';
                 UPDATE runner_pools SET labels='[]' WHERE id='pool-gh';
                 INSERT INTO runner_pool_repositories (pool_id,repository_id,created_at) VALUES ('ci',10,1),('ci',11,2)",
                pool("ci", 5, 5)
            ),
        )
        .await?;
        host_runner(&fleet, "ci", "parked", "10").await?;
        plain_job(&fleet, 300, 1, LABEL).await?;
        sql(
            database(&fleet),
            "UPDATE workflow_runs SET repository_id=11 WHERE id=300",
        )
        .await?;
        fleet
            .setup
            .manager
            .refuse_docker
            .store(true, Ordering::SeqCst);
        let pool = load_pool(&app.database, "ci").await?.context("pool")?;
        let view = ManagerView {
            container_states: HashMap::from([("ctr-parked".to_owned(), "running".to_owned())]),
            ..ManagerView::default()
        };
        reconcile_pool(app, &pool, &view, false, true, kind).await?;
        assert!(
            !fleet.setup.manager.admissions("docker").is_empty(),
            "{kind:?}: the setup, the host was asked"
        );
        assert_eq!(
            removed(&fleet, "parked").await?,
            kind == PassKind::Normal,
            "{kind:?}"
        );
        fleet.finish().await?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Order
// ---------------------------------------------------------------------------

/// The runner of the newest placement for run `id`, brought up by its machine and
/// seen by the pass's fleet step alone.
async fn comes_up(fleet: &Fleet, id: i64) -> Result<(String, PlacementId)> {
    let (runner, placement): (String, String) = sqlx::query_as(
        "SELECT r.id,p.id FROM workload_placements p JOIN runners r ON r.id=p.workload_id WHERE r.target_run_id=?",
    )
    .bind(id)
    .fetch_one(database(fleet))
    .await?;
    let placement = placement.parse()?;
    fleet.prepared(placement).await?;
    fleet::start_prepared(&fleet.setup.app).await?;
    fleet.started(placement).await?;
    fleet::tick(&fleet.setup.app).await?;
    Ok((runner, placement))
}

/// Two waiting runs and a younger plain job, and the places come free one by one:
/// the oldest run is served first, then the other, then the plain job.
#[tokio::test]
async fn places_that_come_free_go_to_the_oldest_run_first() -> Result<()> {
    let (fleet, runners) = fleet_with(2, 2).await?;
    sql(
        database(&fleet),
        "UPDATE runners SET status='busy',busy=1 WHERE pool_id='pool-gh'",
    )
    .await?;
    waiting_run(&fleet, 101, 3).await?;
    waiting_run(&fleet, 100, 6).await?;
    plain_job(&fleet, 200, 1, LABEL).await?;
    fleet.pass().await?;
    round(&fleet).await?;
    assert_eq!(placed(&fleet).await?, [None; 2], "the pool is full");

    ends(&fleet, &runners[0], 1).await?;
    round(&fleet).await?;
    assert_eq!(placed(&fleet).await?[2..], [Some(100)]);
    ends(&fleet, &runners[1], 2).await?;
    round(&fleet).await?;
    assert_eq!(placed(&fleet).await?[2..], [Some(100), Some(101)]);
    let first = comes_up(&fleet, 100).await?;
    sql(
        database(&fleet),
        "UPDATE workflow_jobs SET status='completed',conclusion='success' WHERE id=1000",
    )
    .await?;
    ends(&fleet, &first, 3).await?;
    round(&fleet).await?;
    assert_eq!(placed(&fleet).await?[2..], [Some(100), Some(101), None]);
    fleet.finish().await
}

/// One place comes free, and the pool's other runner is a warm one that would have
/// to give way for the second run. The first run gets the free place. The second
/// waits for its own, which only a pass makes, and keeps it from the plain runners
/// of the pool's minimum meanwhile.
#[tokio::test]
async fn a_run_that_needs_a_warm_runners_place_still_holds_it() -> Result<()> {
    let (fleet, runners) = fleet_with(2, 2).await?;
    sql(
        database(&fleet),
        "UPDATE runner_pools SET min_count=2 WHERE id='pool-gh'",
    )
    .await?;
    later(database(&fleet), 5).await?;
    seen_listening(&fleet.setup).await?;
    waiting_run(&fleet, 101, 3).await?;
    waiting_run(&fleet, 100, 6).await?;
    ends(&fleet, &runners[0], 1).await?;
    for _ in 0..2 {
        round(&fleet).await?;
        assert_eq!(placed(&fleet).await?[2..], [Some(100)]);
        assert_eq!(requests(&fleet, "pool-gh").await?.1, 0, "requests waiting");
        assert!(!removed(&fleet, &runners[1].0).await?, "after the round");
    }

    fleet.pass().await?;
    assert!(removed(&fleet, &runners[1].0).await?, "after a pass");
    round(&fleet).await?;
    assert_eq!(placed(&fleet).await?[2..], [Some(100)], "not proved gone");
    fleet::tick(&fleet.setup.app).await?;
    fleet.cleaned(runners[1].1).await?;
    tick(&fleet, now_millis() + 1_000).await?;
    round(&fleet).await?;
    assert_eq!(placed(&fleet).await?[2..], [Some(100), Some(101)]);
    fleet.finish().await
}

/// Two pools with one label (#439): the run's request waits in the second one, and a
/// place comes free in the first. The round gives the run that place, and the
/// other request goes.
#[tokio::test]
async fn a_run_that_waits_in_another_pool_gets_the_first_place_that_comes_free() -> Result<()> {
    let fleet = two_pools(0).await?;
    sql(
        database(&fleet),
        "UPDATE runner_pools SET min_count=1 WHERE id='pool-gh'",
    )
    .await?;
    let runner = fleet.running().await?;
    sql(
        database(&fleet),
        &format!(
            "UPDATE runner_pools SET min_count=0 WHERE id='pool-gh';
             UPDATE runners SET status='busy',busy=1; {}",
            job(1000, 100, 1, &per_run(100))
        ),
    )
    .await?;
    fleet.pass().await?;
    assert_eq!(
        (
            requests(&fleet, "pool-gh").await?,
            requests(&fleet, "pool-two").await?
        ),
        ((1, 0), (0, 1)),
        "the setup: (placed, waiting) in each pool"
    );
    ends(&fleet, &runner, 1).await?;
    round(&fleet).await?;
    assert_eq!(placed(&fleet).await?, [None, Some(100)]);
    assert_eq!(requests(&fleet, "pool-two").await?, (0, 0));
    fleet.finish().await
}

/// `pool-first`, served before `pool-gh` and on the same machine, for the label
/// `first`; its platform has `placement`.
async fn add_pool_first(fleet: &Fleet, placement: &str) -> Result<()> {
    let database = database(fleet);
    sql(
        database,
        r#"INSERT INTO runner_pools (id,installation_id,name,scope,image,provider,providers,labels,docker_image,tart_image,
               desired_count,min_count,max_count,idle_timeout_minutes,autoscaling_enabled,choose_first,created_at,updated_at)
             SELECT 'pool-first',installation_id,'pool-first',scope,image,provider,providers,'["first"]',docker_image,tart_image,
               0,0,5,idle_timeout_minutes,1,1,20,20 FROM runner_pools WHERE id='pool-gh'"#,
    )
    .await?;
    let target = gridops_core::fleet::targets::pool_targets(database, "pool-first")
        .await?
        .into_iter()
        .next()
        .context("pool-first has a fleet target")?;
    sql(
        database,
        &format!(
            "INSERT INTO pool_execution_profiles (id,pool_id,name,revision,enabled,runtime_kind,execution_os,architecture,mode,
                 requires_docker_socket,all_authorized_hosts,image,labels_json,cpu_millis,memory_mib,disk_bytes,placement,created_at,updated_at)
               SELECT 'c1000000-0000-4000-8000-000000000003','pool-first',name,revision,enabled,runtime_kind,execution_os,architecture,mode,
                 requires_docker_socket,all_authorized_hosts,image,labels_json,cpu_millis,memory_mib,disk_bytes,'{placement}',2,2
                 FROM pool_execution_profiles WHERE pool_id='pool-gh';
             INSERT INTO profile_ci_targets (profile_id,target_id,enabled)
               VALUES ('c1000000-0000-4000-8000-000000000003','{target}',1)"
        ),
    )
    .await
}

/// The place `pool-gh` lost goes to the older job of a pool that comes before it,
/// though that job has no request yet: the round serves every pool in its turn.
#[tokio::test]
async fn an_earlier_pools_job_gets_the_place_the_other_pool_lost() -> Result<()> {
    let (fleet, runners) = fleet_with(1, 5).await?;
    room(&fleet, 1).await?;
    add_pool_first(&fleet, "machines").await?;
    plain_job(&fleet, 200, 1, LABEL).await?;
    plain_job(&fleet, 201, 9, "first").await?;
    ends(&fleet, &runners[0], 1).await?;
    round(&fleet).await?;
    assert_eq!(
        (
            requests(&fleet, "pool-first").await?,
            requests(&fleet, "pool-gh").await?
        ),
        ((1, 0), (1, 1)),
        "(placed, waiting) in the earlier pool, and in the one that lost its runner"
    );
    fleet.finish().await
}

/// An earlier pool that a round may not serve, but that a pass would give the place
/// to, keeps it from the pools behind it: one that may use the built-in host, or
/// one whose circuit is due for a probe. With nothing to start it keeps nothing.
#[tokio::test]
async fn a_pool_the_round_leaves_out_does_not_lose_its_turn() -> Result<()> {
    for (what, change, waits, placed) in [
        ("may use the host", "placement='machines_first'", true, 0),
        ("may use the host", "placement='machines_first'", false, 1),
        ("circuit due", "placement='machines'", true, 0),
    ] {
        let what = format!("{what}, its job waits: {waits}");
        let (fleet, runners) = fleet_with(1, 5).await?;
        room(&fleet, 1).await?;
        add_pool_first(&fleet, "machines").await?;
        let circuit = i64::from(what.starts_with("circuit"));
        sql(
            database(&fleet),
            &format!(
                "UPDATE pool_execution_profiles SET {change} WHERE pool_id='pool-first';
                 UPDATE runner_pools SET provision_circuit_open={circuit},provision_retry_at={circuit} WHERE id='pool-first'"
            ),
        )
        .await?;
        plain_job(&fleet, 200, 1, LABEL).await?;
        if waits {
            plain_job(&fleet, 201, 9, "first").await?;
        }
        ends(&fleet, &runners[0], 1).await?;
        round(&fleet).await?;
        assert_eq!(requests(&fleet, "pool-first").await?, (0, 0), "{what}");
        assert_eq!(
            requests(&fleet, "pool-gh").await?,
            (1 + placed, 0),
            "{what}: (placed, waiting) in the pool behind it"
        );
        if waits {
            fleet.pass().await?;
            assert_eq!(
                requests(&fleet, "pool-first").await?,
                (1, 0),
                "{what}: a pass gives it the place"
            );
        }
        fleet.finish().await?;
    }
    Ok(())
}

/// `pool-first` as the pool of the merges (#461): behind `pool-gh` in every order,
/// on the same machine, and first there if `first`.
async fn add_merge_pool(fleet: &Fleet, first: bool) -> Result<()> {
    add_pool_first(fleet, "machines").await?;
    let config = if first {
        r#"{"first_on_shared_machines":true}"#
    } else {
        "{}"
    };
    sql(
        database(fleet),
        &format!(
            "UPDATE runner_pools SET choose_first=0 WHERE id='pool-first';
             UPDATE pool_execution_profiles SET config_json='{config}' WHERE pool_id='pool-first'"
        ),
    )
    .await
}

/// The requests of the ordinary pool and of the merge pool: (placed, waiting).
async fn both(fleet: &Fleet) -> Result<[(i64, i64); 2]> {
    Ok([
        requests(fleet, "pool-gh").await?,
        requests(fleet, "pool-first").await?,
    ])
}

/// A full machine, and requests of both pools wait, the ordinary pool's far longer.
/// With the setting on, the place that comes free goes to the merge, and the next one
/// to the ordinary pool, since no merge waits any more. With it off, the oldest is first.
#[tokio::test]
async fn a_freed_place_goes_to_the_pool_that_is_first_on_shared_machines() -> Result<()> {
    for first in [true, false] {
        let (fleet, runners) = fleet_with(1, 5).await?;
        room(&fleet, 1).await?;
        add_merge_pool(&fleet, first).await?;
        sql(
            database(&fleet),
            "UPDATE runners SET status='busy',busy=1 WHERE pool_id='pool-gh'",
        )
        .await?;
        plain_job(&fleet, 200, 9, LABEL).await?;
        fleet.pass().await?;
        plain_job(&fleet, 300, 1, "first").await?;
        fleet.pass().await?;
        assert_eq!(both(&fleet).await?, [(1, 1), (0, 1)], "the setup, {first}");

        ends(&fleet, &runners[0], 1).await?;
        round(&fleet).await?;
        let expected = if first {
            [(1, 1), (1, 0)]
        } else {
            [(2, 0), (0, 1)]
        };
        assert_eq!(both(&fleet).await?, expected, "first: {first}");
        // The running one is left alone, however many passes follow.
        fleet.pass().await?;
        assert_eq!(
            both(&fleet).await?,
            expected,
            "first: {first}, a pass later"
        );
        fleet.finish().await?;
    }
    Ok(())
}

/// Neither job has a request yet when the place is free. The pool that is first asks
/// first, in a pass as in an early round: a request is placed as soon as it is made.
#[tokio::test]
async fn the_pool_that_is_first_also_asks_first() -> Result<()> {
    for (first, early) in [(true, true), (true, false), (false, true), (false, false)] {
        let (fleet, runners) = fleet_with(1, 5).await?;
        room(&fleet, 1).await?;
        add_merge_pool(&fleet, first).await?;
        ends(&fleet, &runners[0], 1).await?;
        plain_job(&fleet, 200, 9, LABEL).await?;
        plain_job(&fleet, 300, 1, "first").await?;
        if early {
            round(&fleet).await?;
        } else {
            fleet.pass().await?;
        }
        let [ordinary, merges] = both(&fleet).await?;
        assert_eq!(
            (ordinary.0 - 1, merges.0),
            if first { (0, 1) } else { (1, 0) },
            "first: {first}, early: {early}: placed (ordinary, merges)"
        );
        fleet.finish().await?;
    }
    Ok(())
}

/// A pool with an automatic limit (#461): a pass and an early round first bring it up to date
/// with the machine's budget, whatever number was there.
#[tokio::test]
async fn a_pass_and_a_round_bring_an_automatic_limit_up_to_date() -> Result<()> {
    let (fleet, _runners) = fleet_with(1, 5).await?;
    for (automatic, early, places, expected) in [
        (false, false, 3, 5),
        (true, false, 3, 3),
        (true, true, 4, 4),
    ] {
        sql(
            database(&fleet),
            &format!("UPDATE pool_execution_profiles SET config_json=json_set(config_json,'$.automatic_limit',json('{automatic}')) WHERE pool_id='pool-gh'"),
        )
        .await?;
        room(&fleet, places).await?;
        if early {
            round(&fleet).await?;
        } else {
            fleet.pass().await?;
        }
        let limit: i64 =
            sqlx::query_scalar("SELECT max_count FROM runner_pools WHERE id='pool-gh'")
                .fetch_one(database(&fleet))
                .await?;
        assert_eq!(limit, expected, "automatic: {automatic}, early: {early}");
    }
    fleet.finish().await
}

/// The automatic limit of `pool-gh` as it is stored, and how many runners each of its
/// machines holds.
async fn limit_and_held(fleet: &Fleet, other: &str) -> Result<(i64, i64, i64)> {
    let held = |host: &str| {
        format!(
            "SELECT COUNT(DISTINCT p.id) FROM workload_placements p JOIN capacity_allocations a ON a.placement_id=p.id
              WHERE p.host_id='{host}' AND a.state!='released'"
        )
    };
    Ok((
        number(
            fleet,
            "SELECT max_count FROM runner_pools WHERE id='pool-gh'",
        )
        .await?,
        number(fleet, &held(HOST)).await?,
        number(fleet, &held(other)).await?,
    ))
}

/// #492: two machines with two places each, all with a job, and one drains. A place that
/// comes free on the other one gets its next runner at once, and the limit falls only as the
/// draining machine empties.
#[tokio::test]
async fn a_draining_machine_costs_the_other_machines_no_place() -> Result<()> {
    let (mut fleet, mut runners) = fleet_with(2, 10).await?;
    room(&fleet, 2).await?;
    let other = fleet.add_machine(1, 2_500).await?.to_string();
    for count in 3..=4 {
        sql(
            database(&fleet),
            &format!(
                "UPDATE runner_pools SET min_count={count},desired_count={count} WHERE id='pool-gh'"
            ),
        )
        .await?;
        runners.push(fleet.running().await?);
    }
    sql(
        database(&fleet),
        "UPDATE runners SET status='busy',busy=1;
         UPDATE runner_pools SET min_count=0 WHERE id='pool-gh';
         UPDATE fleet_hosts SET max_pending_prepares=5;
         UPDATE pool_execution_profiles SET config_json=json_set(config_json,'$.automatic_limit',json('true')) WHERE pool_id='pool-gh'",
    )
    .await?;
    for id in 1..=6 {
        plain_job(&fleet, 100 + id, 5, LABEL).await?;
    }
    fleet.pass().await?;
    assert_eq!(limit_and_held(&fleet, &other).await?, (4, 2, 2));

    sql(
        database(&fleet),
        &format!("UPDATE fleet_hosts SET lifecycle_state='draining' WHERE id='{other}'"),
    )
    .await?;
    fleet.pass().await?;
    assert_eq!(
        limit_and_held(&fleet, &other).await?,
        (4, 2, 2),
        "its runners still run"
    );
    ends(&fleet, &runners[0], 1).await?;
    assert_eq!(limit_and_held(&fleet, &other).await?.1, 1, "one place free");
    fleet.pass().await?;
    assert_eq!(
        limit_and_held(&fleet, &other).await?,
        (4, 2, 2),
        "the free place has its next runner"
    );
    // While its runner has ended but is not proved gone, it still counts.
    fleet.fresh().await?;
    job_ended(&fleet, &runners[2].0, 3).await?;
    tick(&fleet, now_millis() + 1_000).await?;
    fleet.pass().await?;
    assert_eq!(
        limit_and_held(&fleet, &other).await?,
        (4, 2, 2),
        "no runner of the other machine is given up for it"
    );
    for (runner, job, limit) in [(&runners[2], 3, 3), (&runners[3], 4, 2)] {
        ends(&fleet, runner, job).await?;
        fleet.pass().await?;
        assert_eq!(
            limit_and_held(&fleet, &other).await?,
            (limit, 2, limit - 2),
            "the draining machine gets no other runner"
        );
    }
    fleet.finish().await
}

/// Merges wait all the time, and the ordinary pool got no place for an hour. Its
/// requests are given up after ten minutes and made anew, and still the next place is
/// its own; the one after that is the merges' again.
#[tokio::test]
async fn a_pool_without_a_place_for_an_hour_gets_the_next_one_before_the_first_pool() -> Result<()>
{
    for (minutes, placed) in [(61, [1, 1]), (30, [0, 2])] {
        let (fleet, runners) = fleet_with(1, 5).await?;
        room(&fleet, 1).await?;
        add_merge_pool(&fleet, true).await?;
        sql(
            database(&fleet),
            "UPDATE runners SET status='busy',busy=1 WHERE pool_id='pool-gh'",
        )
        .await?;
        for id in 0..2 {
            plain_job(&fleet, 200 + id, 9, LABEL).await?;
            plain_job(&fleet, 300 + id, 1, "first").await?;
        }
        fleet.pass().await?;
        assert_eq!(both(&fleet).await?, [(1, 2), (0, 2)], "the setup");
        sql(
            database(&fleet),
            &format!(
                "UPDATE workload_intents SET created_at=created_at-{minutes}*60000 WHERE status='admitted';
                 DROP TRIGGER fleet_operations_immutable_request;
                 UPDATE fleet_operations SET created_at=created_at-11*60000
                  WHERE id IN (SELECT id FROM workload_intents WHERE status='queued')"
            ),
        )
        .await?;
        for _ in 0..2 {
            fleet.pass().await?;
        }
        assert_eq!(both(&fleet).await?, [(1, 2), (0, 2)], "asked anew");
        let given_up: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM workload_intents WHERE status='cancelled'")
                .fetch_one(database(&fleet))
                .await?;
        assert_eq!(given_up, 4, "the first requests of both pools");

        ends(&fleet, &runners[0], 1).await?;
        round(&fleet).await?;
        let [ordinary, merges] = both(&fleet).await?;
        assert_eq!(
            [ordinary.0 - 1, merges.0],
            [placed[0], 1 - placed[0]],
            "the first place, {minutes} minutes after the ordinary pool's last"
        );
        room(&fleet, 2).await?;
        fleet.pass().await?;
        let [ordinary, merges] = both(&fleet).await?;
        assert_eq!(
            [ordinary.0 - 1, merges.0],
            placed,
            "the second place, {minutes} minutes"
        );
        fleet.finish().await?;
    }
    Ok(())
}

/// The first pool takes no more than its maximum, and no place is held for it: what it
/// can't use goes to the ordinary pool at once.
#[tokio::test]
async fn the_first_pool_keeps_its_maximum_and_no_place_stays_empty_for_it() -> Result<()> {
    for (merges, maximum, taken) in [(0, 5, 0), (3, 1, 1)] {
        let (fleet, runners) = fleet_with(2, 5).await?;
        room(&fleet, 2).await?;
        add_merge_pool(&fleet, true).await?;
        sql(
            database(&fleet),
            &format!("UPDATE runner_pools SET max_count={maximum} WHERE id='pool-first'"),
        )
        .await?;
        for id in 0..merges {
            plain_job(&fleet, 300 + id, 1, "first").await?;
        }
        for id in 0..3 {
            plain_job(&fleet, 200 + id, 1, LABEL).await?;
        }
        for (runner, job) in runners.iter().zip(1..) {
            ends(&fleet, runner, job).await?;
        }
        round(&fleet).await?;
        let [ordinary, first] = both(&fleet).await?;
        assert_eq!(
            (ordinary.0 - 2, first.0),
            (2 - taken, taken),
            "{merges} merges wait, at most {maximum}: placed (ordinary, merges)"
        );
        fleet.finish().await?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Limits
// ---------------------------------------------------------------------------

/// A pool at its maximum gets nothing. When three runners end at once and six jobs
/// wait, it gets no more than its maximum, and its machine no more than it has
/// room for.
#[tokio::test]
async fn a_round_keeps_the_pools_maximum_and_the_machines_budget() -> Result<()> {
    let (fleet, runners) = fleet_with(3, 3).await?;
    sql(database(&fleet), "UPDATE runners SET status='busy',busy=1").await?;
    for id in 200..206 {
        plain_job(&fleet, id, 1, LABEL).await?;
    }
    round(&fleet).await?;
    assert_eq!(requests(&fleet, "pool-gh").await?, (3, 0), "full");
    room(&fleet, 2).await?;
    for (runner, job) in runners.iter().zip(1..) {
        ends(&fleet, runner, job).await?;
    }
    for _ in 0..3 {
        round(&fleet).await?;
        assert_eq!(
            requests(&fleet, "pool-gh").await?,
            (3 + 2, 1),
            "(placed, waiting): two fit the machine, three the pool"
        );
    }
    fleet.finish().await
}

/// Rounds and a pass at once start each runner once. Beside a pass of another
/// process the pool's maximum holds.
#[tokio::test]
async fn a_round_and_a_pass_at_once_start_no_runner_twice() -> Result<()> {
    for attempt in 0..4 {
        let (fleet, _) = fleet_with(0, 10).await?;
        for id in 200..203 {
            plain_job(&fleet, id, 1, LABEL).await?;
        }
        waiting_run(&fleet, 100, 2).await?;
        let (first, passed, second) = tokio::join!(round(&fleet), fleet.pass(), round(&fleet));
        first?;
        passed?;
        second?;
        assert_eq!(
            number(&fleet, "SELECT COUNT(*) FROM runners").await?,
            4,
            "attempt {attempt}: one for each job"
        );
        fleet.finish().await?;
    }
    let (fleet, _) = fleet_with(0, 3).await?;
    for id in 200..206 {
        plain_job(&fleet, id, 1, LABEL).await?;
    }
    let other = fleet.setup.second_reconciler().await?;
    let (first, _) = tokio::join!(round(&fleet), run_pass(&other));
    first?;
    round(&fleet).await?;
    assert_eq!(number(&fleet, "SELECT COUNT(*) FROM runners").await?, 3);
    other.database.close().await;
    fleet.finish().await
}

/// No round runs while a pass goes over the pools, and no pass while a round does:
/// the pass waits at its pool loop until the round is over.
#[tokio::test]
async fn a_pass_goes_over_the_pools_only_once_the_round_is_over() -> Result<()> {
    let (fleet, _) = fleet_with(0, 10).await?;
    plain_job(&fleet, 200, 1, LABEL).await?;
    let app = &fleet.setup.app;
    let lists = fleet.setup.manager.list_queries().len();
    let round_runs = app.early.gate().await;
    let watched = async {
        while fleet.setup.manager.list_queries().len() == lists {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
        let started = number(&fleet, "SELECT COUNT(*) FROM runners").await;
        drop(round_runs);
        started
    };
    let (passed, started) = tokio::join!(fleet.pass(), watched);
    passed?;
    assert_eq!(started?, 0, "while the round runs");
    assert_eq!(number(&fleet, "SELECT COUNT(*) FROM runners").await?, 1);
    fleet.finish().await
}

/// The wake is not lost when placing the requests that wait fails.
#[tokio::test]
async fn a_place_wakes_the_round_although_the_waiting_requests_could_not_be_placed() -> Result<()> {
    let (fleet, runners) = fleet_with(1, 2).await?;
    room(&fleet, 1).await?;
    plain_job(&fleet, 200, 1, LABEL).await?;
    sql(
        database(&fleet),
        "UPDATE runners SET status='busy',busy=1;
         UPDATE runner_pools SET desired_count=2 WHERE id='pool-gh'",
    )
    .await?;
    fleet.pass().await?;
    assert_eq!(requests(&fleet, "pool-gh").await?, (1, 1), "the setup");
    woken(&fleet.setup.app);
    sqlx::raw_sql(
        "CREATE TRIGGER no_placement BEFORE INSERT ON workload_placements
         BEGIN SELECT RAISE(ABORT,'no placement'); END;",
    )
    .execute(database(&fleet))
    .await?;
    ends(&fleet, &runners[0], 1).await?;
    assert_eq!(requests(&fleet, "pool-gh").await?, (1, 1), "not placed");
    assert!(woken(&fleet.setup.app), "the round is woken");
    fleet.finish().await
}

/// A round withdraws a younger plain request that waits in front of a machine an
/// older run needs, just as a pass does, and the runner that is up stays. The pass
/// after either asks for the plain one again, behind the run, and there it stays.
#[tokio::test]
async fn a_round_withdraws_only_the_request_behind_an_older_run() -> Result<()> {
    for early in [true, false] {
        let (fleet, runners) = fleet_with(1, 2).await?;
        room(&fleet, 1).await?;
        plain_job(&fleet, 200, 1, LABEL).await?;
        sql(
            database(&fleet),
            "UPDATE runners SET status='busy',busy=1;
             UPDATE runner_pools SET desired_count=2 WHERE id='pool-gh'",
        )
        .await?;
        fleet.pass().await?;
        assert_eq!(requests(&fleet, "pool-gh").await?, (1, 1), "the setup");
        waiting_run(&fleet, 100, 6).await?;
        if early {
            round(&fleet).await?;
        } else {
            fleet.pass().await?;
        }
        assert_eq!(in_line(&fleet).await?, [Some(100)], "early: {early}");
        for _ in 0..2 {
            fleet.pass().await?;
            assert_eq!(in_line(&fleet).await?, [Some(100), None], "early: {early}");
            round(&fleet).await?;
            assert_eq!(in_line(&fleet).await?, [Some(100), None], "early: {early}");
        }
        assert_eq!(requests(&fleet, "pool-gh").await?.0, 1, "early: {early}");
        assert!(!removed(&fleet, &runners[0].0).await?, "early: {early}");
        fleet.finish().await?;
    }
    Ok(())
}

/// The start requests that wait for a machine, the oldest first: the run each is for,
/// none for a plain one.
async fn in_line(fleet: &Fleet) -> Result<Vec<Option<i64>>> {
    Ok(sqlx::query_scalar(
        "SELECT asking.target_run_id FROM workload_intents request JOIN runners asking ON asking.id=request.workload_id
          WHERE request.status='queued' ORDER BY request.created_at,request.id",
    )
    .fetch_all(database(fleet))
    .await?)
}

// ---------------------------------------------------------------------------
// Which pools
// ---------------------------------------------------------------------------

/// A pool that is left out and has no place for another runner, since each is held by
/// a busy one, keeps no machine from the pools behind it: a pass would start nothing
/// for it either. A start request that no machine has taken yet holds no place.
#[tokio::test]
async fn a_full_pool_the_round_leaves_out_holds_up_nobody() -> Result<()> {
    const HOLDS_IT: &str = "d1000000-0000-4000-8000-000000000001";
    const REQUEST: &str = "d2000000-0000-4000-8000-000000000001";
    for (status, busy, queued, placed) in [
        ("busy", 1, false, 1),
        ("online", 0, false, 0),
        ("starting", 0, false, 1),
        ("starting", 0, true, 0),
    ] {
        let what = format!("its runner is {status}, its request waits: {queued}");
        let (fleet, runners) = fleet_with(1, 5).await?;
        room(&fleet, 1).await?;
        add_pool_first(&fleet, "machines_first").await?;
        host_runner(&fleet, "pool-first", HOLDS_IT, "NULL").await?;
        sql(
            database(&fleet),
            &format!(
                "UPDATE runners SET busy={busy},status='{status}' WHERE id='{HOLDS_IT}';
                 UPDATE runner_pools SET min_count=0,desired_count=1,max_count=1 WHERE id='pool-first'"
            ),
        )
        .await?;
        if queued {
            // Of an older revision of the platform, so that no machine takes it here.
            sql(
                database(&fleet),
                &format!(
                    "INSERT INTO fleet_operations (id,kind,principal_kind,principal_scope,idempotency_key,request_hash,status,created_at,updated_at)
                       VALUES ('{REQUEST}','submit_workload','reconciler','controller:reconciler','runner:{HOLDS_IT}','hash','queued',1,1);
                     INSERT INTO workload_intents (id,workload_id,generation,kind,pool_id,profile_id,target_id,expected_profile_revision,status,created_at,updated_at)
                       SELECT '{REQUEST}','{HOLDS_IT}',1,'ci_runner','pool-first',profile.id,target.target_id,profile.revision+7,'queued',1,1
                         FROM pool_execution_profiles profile JOIN profile_ci_targets target ON target.profile_id=profile.id
                        WHERE profile.pool_id='pool-first' LIMIT 1"
                ),
            )
            .await?;
            assert_eq!(requests(&fleet, "pool-first").await?, (0, 1), "{what}");
        }
        plain_job(&fleet, 200, 1, LABEL).await?;
        plain_job(&fleet, 201, 9, "first").await?;
        assert_eq!(
            assigned_queued_jobs(database(&fleet), "pool-first").await?,
            1,
            "its job waits; {what}"
        );
        ends(&fleet, &runners[0], 1).await?;
        round(&fleet).await?;
        assert_eq!(
            requests(&fleet, "pool-gh").await?,
            (1 + placed, 0),
            "{what}"
        );
        fleet.finish().await?;
    }
    Ok(())
}

/// A pool that may use the built-in host is left to the pass. One that may not is
/// served, with that host on or off, and its runners still on that host keep their
/// status: a round has not asked the manager for them.
#[tokio::test]
async fn a_pool_that_may_use_the_built_in_host_waits_for_the_pass() -> Result<()> {
    for (placement, host_on, served) in [
        ("machines_first", true, false),
        ("host_first", true, false),
        ("machines_first", false, true),
        ("machines", true, true),
    ] {
        let what = format!("{placement}, the host on: {host_on}");
        let (fleet, _) = fleet_with(0, 5).await?;
        sql(
            database(&fleet),
            &format!(
                "UPDATE pool_execution_profiles SET placement='{placement}';
                 UPDATE settings SET value='{host_on}' WHERE key='{}'",
                gridops_core::builtin_host::SETTING_KEY
            ),
        )
        .await?;
        host_runner(&fleet, "pool-gh", "on-host", "NULL").await?;
        sql(
            database(&fleet),
            "UPDATE runners SET busy=1,status='busy' WHERE id='on-host'",
        )
        .await?;
        plain_job(&fleet, 200, 1, LABEL).await?;
        let asked = calls(&fleet);
        round(&fleet).await?;
        assert_eq!(
            requests(&fleet, "pool-gh").await?,
            (i64::from(served), 0),
            "{what}"
        );
        assert_eq!(calls(&fleet), asked, "{what}");
        assert_eq!(
            number(
                &fleet,
                "SELECT COUNT(*) FROM runners WHERE id='on-host' AND status='busy'"
            )
            .await?,
            1,
            "{what}: the runner on the host"
        );
        fleet.finish().await?;
    }
    Ok(())
}

/// Where a pass would start nothing a round starts nothing either, nor does it try
/// a pool whose circuit is open: the probe of an open circuit is the pass's.
#[tokio::test]
async fn a_round_starts_nothing_where_starts_are_stopped() -> Result<()> {
    let (fleet, _) = fleet_with(0, 5).await?;
    plain_job(&fleet, 200, 1, LABEL).await?;
    let soon = now_millis() + 600_000;
    let of_pool = |change: &str| format!("UPDATE runner_pools SET {change} WHERE id='pool-gh'");
    let running = "paused=0,state='active',provision_circuit_open=0,provision_retry_at=NULL,provision_failure_count=0";
    for (what, stop) in [
        ("paused", of_pool("paused=1")),
        ("being deleted", of_pool("state='deleting'")),
        (
            "circuit open",
            of_pool(&format!(
                "provision_circuit_open=1,provision_failure_count=3,provision_retry_at={soon}"
            )),
        ),
        (
            "circuit due for a probe",
            of_pool("provision_circuit_open=1,provision_failure_count=3,provision_retry_at=1"),
        ),
        (
            "backing off",
            of_pool(&format!(
                "provision_failure_count=1,provision_retry_at={soon}"
            )),
        ),
        (
            "provisioning paused",
            "INSERT OR REPLACE INTO settings (key,value,updated_at) VALUES ('provisioningPaused','true',1)"
                .to_owned(),
        ),
    ] {
        sql(database(&fleet), &stop).await?;
        round(&fleet).await?;
        assert_eq!(
            number(&fleet, "SELECT COUNT(*) FROM runners").await?,
            0,
            "{what}"
        );
        sql(
            database(&fleet),
            &format!(
                "{}; DELETE FROM settings WHERE key='provisioningPaused'",
                of_pool(running)
            ),
        )
        .await?;
    }
    round(&fleet).await?;
    assert_eq!(
        requests(&fleet, "pool-gh").await?,
        (1, 0),
        "with nothing in its way"
    );
    fleet.finish().await
}

// ---------------------------------------------------------------------------
// What it costs
// ---------------------------------------------------------------------------

/// Twenty rounds with nothing to start commit nothing, also while jobs wait for a
/// full pool.
#[tokio::test]
async fn twenty_quiet_rounds_write_nothing() -> Result<()> {
    let (fleet, _) = fleet_with(1, 1).await?;
    sql(database(&fleet), "UPDATE runners SET status='busy',busy=1").await?;
    let mut observer = database(&fleet).acquire().await?;
    for jobs_wait in [false, true] {
        if jobs_wait {
            plain_job(&fleet, 200, 5, LABEL).await?;
            waiting_run(&fleet, 100, 3).await?;
        }
        fleet.pass().await?;
        // It changes in a connection whenever another one commits.
        let mut version = async || {
            sqlx::query_scalar::<_, i64>("PRAGMA data_version")
                .fetch_one(&mut *observer)
                .await
        };
        let before = version().await?;
        for _ in 0..20 {
            early_pass::round(&fleet.setup.app).await?;
        }
        assert_eq!(version().await?, before, "jobs wait: {jobs_wait}");
    }
    drop(observer);
    fleet.finish().await
}

/// The reads that decide whether a pool needs a round go through an index, however
/// long the history is.
#[tokio::test]
async fn the_reads_before_a_round_walk_no_history() -> Result<()> {
    let (fleet, _) = fleet_with(0, 1).await?;
    sql(
        database(&fleet),
        &format!(
            "{} WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<5000)
             INSERT INTO runners (id,pool_id,name,status,busy,created_at,updated_at,deleted_at)
               SELECT 'gone-'||i,'pool-gh','gone-'||i,'deleted',0,i,i,i FROM n;
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<5000)
             INSERT INTO workflow_jobs (id,run_id,name,status,conclusion,labels,html_url,created_at,updated_at)
               SELECT 90000+i,300,'done','completed','success','[]','https://github.com',i,i FROM n;
             ANALYZE;",
            run(300, "push", "main")
        ),
    )
    .await?;
    // One that knows the statistics: which connection of the pool does is chance.
    let mut connection = database(&fleet).acquire().await?;
    sqlx::raw_sql("ANALYZE").execute(&mut *connection).await?;
    for (statement, indexes) in [
        (
            early_pass::A_JOB_WAITS,
            [
                "workflow_jobs_open_created_idx",
                "gitlab_jobs_active_created_idx",
            ],
        ),
        (
            ACTIVE_PLAIN_RUNNERS,
            ["(pool_id=? AND status=?)", "runners_pool_status_idx"],
        ),
        (
            early_pass::MAY_GET_A_RUNNER,
            ["(pool_id=? AND status=?)", "runners_pool_status_idx"],
        ),
    ] {
        let plan: Vec<String> = sqlx::query(sqlx::AssertSqlSafe(format!(
            "EXPLAIN QUERY PLAN {statement}"
        )))
        .fetch_all(&mut *connection)
        .await?
        .iter()
        .map(|row| row.get("detail"))
        .collect();
        for index in indexes {
            assert!(
                plan.iter().any(|step| step.contains(index)),
                "{index}: {plan:#?}"
            );
        }
    }
    drop(connection);
    fleet.finish().await
}

/// The first wake is answered at once. Those that come while a round runs, or within
/// the gap after it, make one more round together, also when a round fails; without
/// a wake there is none.
#[tokio::test(start_paused = true)]
async fn many_wakes_make_one_round_in_each_gap() -> Result<()> {
    for fails in [false, true] {
        let early = Arc::new(EarlyPass::default());
        let rounds = Arc::new(AtomicUsize::new(0));
        let (waiting, counted) = (Arc::clone(&early), Arc::clone(&rounds));
        let worker = tokio::spawn(async move {
            bundled(&waiting, || async {
                counted.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(200)).await;
                if fails {
                    bail!("the round fails");
                }
                Ok(())
            })
            .await;
        });
        tokio::time::sleep(Duration::from_secs(60)).await;
        assert_eq!(rounds.load(Ordering::SeqCst), 0, "no wake, no round");
        for _ in 0..30 {
            early.wake();
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert_eq!(rounds.load(Ordering::SeqCst), 1, "at once, and only one");
        tokio::time::sleep(ROUND_GAP).await;
        assert_eq!(rounds.load(Ordering::SeqCst), 2, "one more for the others");
        tokio::time::sleep(Duration::from_secs(600)).await;
        assert_eq!(rounds.load(Ordering::SeqCst), 2, "and no other");
        worker.abort();
    }
    Ok(())
}
