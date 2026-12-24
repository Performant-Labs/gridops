//! Starts that cannot be made (#409): a start that fails, waits or is refused,
//! or a machine that says nothing, must harm no runner and no job that is fine.
//! And the limits of a pool and of a machine, whatever kinds of runner fill
//! them. A pool's desired count means its plain runners only.
//!
//! Whole reconciler passes through the stand-ins of the parent module, on the
//! real database file.

use super::two_pools::{job_reported, placed_for_the_run};
use super::*;

pub(super) const SECOND_HOST: &str = "b1000000-0000-4000-8000-000000000002";

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

pub(super) async fn number(database: &SqlitePool, sql: &str) -> Result<i64> {
    Ok(sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
        .fetch_one(database)
        .await?)
}

/// The runner rows of `pool` still in service, for `run` (`None`: plain).
pub(super) async fn rows_in_service(
    database: &SqlitePool,
    pool: &str,
    run: Option<i64>,
) -> Result<i64> {
    let run = run.map_or("IS NULL".to_owned(), |run| format!("={run}"));
    number(
        database,
        &format!(
            "SELECT COUNT(*) FROM runners WHERE pool_id='{pool}' AND target_run_id {run}
               AND deleted_at IS NULL AND status IN ('starting','online','idle','busy','paused','stopped')"
        ),
    )
    .await
}

/// The plain runners registered at GitHub that are still in service.
async fn warm(setup: &Setup) -> Result<usize> {
    Ok(in_service(setup).await?.get(&None).copied().unwrap_or(0))
}

/// What has been written about runners and by whom: events, audit entries,
/// runner rows and start requests.
pub(super) async fn written(database: &SqlitePool) -> Result<[i64; 4]> {
    let mut counts = [0; 4];
    for (at, table) in [
        "runner_events",
        "audit_events",
        "runners",
        "workload_intents",
    ]
    .into_iter()
    .enumerate()
    {
        counts[at] = number(database, &format!("SELECT COUNT(*) FROM {table}")).await?;
    }
    Ok(counts)
}

/// A job of `run`, waiting `minutes` for its run's label on `os`.
pub(super) fn job_on(id: i64, run: i64, minutes: i64, os: &str) -> String {
    job(id, run, minutes, &format!("{}\",\"{os}", per_run(run)))
}

/// A machine's last word was `minutes` ago.
pub(super) async fn last_heard(database: &SqlitePool, host: &str, minutes: i64) -> Result<()> {
    let at = now_millis() - minutes * MINUTE;
    sql(
        database,
        &format!(
            "UPDATE fleet_hosts SET last_heartbeat_at={at},last_inventory_at={at},authority_expires_at={at}+90000 WHERE id='{host}'"
        ),
    )
    .await
}

/// Keeps a machine's heartbeat, authority and probe current, as its agent does.
pub(super) async fn heard(database: &SqlitePool, host: &str) -> Result<()> {
    last_heard(database, host, 0).await?;
    sql(
        database,
        &format!(
            "UPDATE host_backends SET last_probed_at={} WHERE host_id='{host}'",
            now_millis()
        ),
    )
    .await
}

/// A second machine for `pool-gh`, with a platform of its own: macOS on Tart,
/// or Linux on arm64. It has room for `cpu_millis`, and a runner takes 1000.
pub(super) async fn add_platform(
    database: &SqlitePool,
    macos: bool,
    cpu_millis: i64,
) -> Result<()> {
    let (host_os, runtime, os) = if macos {
        ("macos", "tart_vm", "macos")
    } else {
        ("linux", "docker", "linux")
    };
    let image = if macos { "'base'" } else { "image" };
    add_platform_profile(database, runtime, os, image).await?;
    sql(
        database,
        &format!(
            "INSERT INTO fleet_hosts (id,name,host_os,architecture,enrollment_state,lifecycle_state,integrity_state,epoch,
                 boot_id,agent_session_id,authority_incarnation,last_heartbeat_at,last_inventory_at,authority_expires_at,
                 inventory_complete,inventory_epoch,inventory_session_id,inventory_boot_id,pressure_state,created_at,updated_at)
               SELECT '{SECOND_HOST}','second-machine','{host_os}','arm64',enrollment_state,lifecycle_state,integrity_state,epoch,
                 boot_id,agent_session_id,authority_incarnation,last_heartbeat_at,last_inventory_at,authority_expires_at,
                 inventory_complete,inventory_epoch,inventory_session_id,inventory_boot_id,pressure_state,created_at,updated_at
                 FROM fleet_hosts WHERE id='{HOST}';
             INSERT INTO host_resource_domains (id,host_id,parent_domain_id,name,cpu_millis,memory_mib,disk_bytes)
               SELECT 'b2000000-0000-4000-8000-000000000002','{SECOND_HOST}',NULL,name,{cpu_millis},memory_mib,disk_bytes
                 FROM host_resource_domains WHERE host_id='{HOST}';
             INSERT INTO host_backends (id,host_id,domain_id,runtime_kind,execution_os,architecture,readiness,enabled,
                 capabilities_json,last_probed_at,probe_epoch,probe_session_id,probe_boot_id,probe_incarnation,created_at,updated_at)
               SELECT 'b3000000-0000-4000-8000-000000000002','{SECOND_HOST}','b2000000-0000-4000-8000-000000000002','{runtime}',
                 '{os}','arm64',readiness,enabled,
                 json_set(capabilities_json,'$.runtime_kind','{runtime}','$.execution_os','{os}','$.architecture','arm64'),
                 last_probed_at,probe_epoch,probe_session_id,probe_boot_id,probe_incarnation,created_at,updated_at
                 FROM host_backends WHERE host_id='{HOST}';
             INSERT INTO host_target_grants (host_id,target_id,allow_schedule,allow_docker_socket,revision)
               SELECT '{SECOND_HOST}',target_id,allow_schedule,allow_docker_socket,revision
                 FROM host_target_grants WHERE host_id='{HOST}';"
        ),
    )
    .await
}

/// The second platform alone: `pool-gh` has it, but no machine offers it.
async fn add_platform_profile(
    database: &SqlitePool,
    runtime: &str,
    os: &str,
    image: &str,
) -> Result<()> {
    sql(
        database,
        &format!(
            "INSERT INTO pool_execution_profiles (id,pool_id,name,revision,enabled,runtime_kind,execution_os,architecture,mode,
                 requires_docker_socket,all_authorized_hosts,image,labels_json,cpu_millis,memory_mib,disk_bytes,placement,created_at,updated_at)
               SELECT 'c1000000-0000-4000-8000-000000000409',pool_id,'second',1,1,'{runtime}','{os}','arm64','ephemeral',
                 0,1,{image},'[]',1000,1024,0,'machines',2,2 FROM pool_execution_profiles ORDER BY created_at LIMIT 1;
             INSERT INTO profile_ci_targets (profile_id,target_id,enabled)
               SELECT 'c1000000-0000-4000-8000-000000000409',target_id,1 FROM profile_ci_targets LIMIT 1;"
        ),
    )
    .await
}

/// A pool of Docker and Tart runners on the built-in host.
pub(super) fn two_provider_pool(id: &str, max: i64, created_at: i64) -> String {
    format!(
        "{} UPDATE runner_pools SET providers='[\"docker\",\"tart\"]',tart_image='base' WHERE id='{id}';",
        pool(id, max, created_at)
    )
}

// ---------------------------------------------------------------------------
// A start that fails costs no runner that is fine
// ---------------------------------------------------------------------------

/// Three warm plain runners survive a run whose runner fails to start, pass
/// after pass: with the setting on and off, with and without plain jobs
/// waiting.
#[tokio::test]
async fn a_failed_per_run_start_removes_no_warm_plain_runner() -> Result<()> {
    for on in [true, false] {
        for plain_jobs in [0, 2] {
            let what = format!("setting on: {on}, plain jobs waiting: {plain_jobs}");
            let setup = setup(&format!(
                "{} UPDATE runner_pools SET min_count=3,desired_count=3 WHERE id='ci';",
                pool("ci", 8, 9)
            ))
            .await?;
            let database = &setup.app.database;
            switch(database, on).await?;
            pass(&setup).await?;
            assert_eq!(warm(&setup).await?, 3, "{what}: the setup");
            sql(
                database,
                "UPDATE runner_pools SET min_count=0 WHERE id='ci'",
            )
            .await?;
            pass(&setup).await?;
            if plain_jobs > 0 {
                let jobs = (0..plain_jobs)
                    .map(|index| job(2000 + index, 200, 1, LABEL))
                    .collect::<String>();
                sql(
                    database,
                    &format!("{}{jobs}", run(200, "pull_request", "topic")),
                )
                .await?;
            }
            sql(database, &waiting_run(100, 1, 1)).await?;
            setup.manager.docker_fails.store(true, Ordering::SeqCst);
            for round in 1..=6 {
                pass(&setup).await?;
                assert_eq!(warm(&setup).await?, 3, "{what}, pass {round}");
                if round % 2 == 0 {
                    later(database, 20).await?;
                }
            }
            setup.finish().await?;
        }
    }
    Ok(())
}

/// A machine that fails a per-run start and then takes the retry: the pool's
/// two plain runners stay.
#[tokio::test]
async fn a_failed_machine_start_whose_retry_works_removes_no_plain_runner() -> Result<()> {
    let fleet = fleet(1).await?;
    let database = &fleet.setup.app.database;
    sql(
        database,
        "INSERT INTO runners (id,pool_id,name,status,busy,created_at,updated_at,registered_at)
           SELECT 'w'||value,'pool-gh','w'||value,'online',0,unixepoch()*1000,unixepoch()*1000,unixepoch()*1000 FROM json_each('[1,2]');
         UPDATE runner_pools SET desired_count=2 WHERE id='pool-gh'",
    )
    .await?;
    let (_, placement) = fleet.registered().await?;
    fleet
        .failed(placement, "start_runner", FailureCode::Dependency, None)
        .await?;
    for round in 1..=2 {
        fleet.pass().await?;
        assert_eq!(
            rows_in_service(database, "pool-gh", None).await?,
            2,
            "after the failure, pass {round}"
        );
    }
    let (_, retry) = fleet.newest().await?;
    fleet.prepared(retry).await?;
    fleet.pass().await?;
    fleet.started(retry).await?;
    fleet.pass().await?;
    fleet.pass().await?;
    assert_eq!(rows_in_service(database, "pool-gh", None).await?, 2);
    assert_eq!(rows_in_service(database, "pool-gh", Some(100)).await?, 1);
    fleet.finish().await
}

/// A machine's per-run runner that has done its job is marked failed before
/// the pool's pass. No plain runner is started in its place.
#[tokio::test]
async fn a_finished_per_run_machine_runner_is_not_replaced_by_a_plain_one() -> Result<()> {
    let fleet = fleet(1).await?;
    let database = &fleet.setup.app.database;
    let (runner, _) = fleet.running().await?;
    sql(
        database,
        &format!(
            "UPDATE workflow_jobs SET status='completed',conclusion='success',completed_at=updated_at WHERE id=1000;
             UPDATE runners SET status='failed' WHERE id='{runner}'"
        ),
    )
    .await?;
    for _ in 0..3 {
        fleet.pass().await?;
    }
    assert_eq!(
        number(
            database,
            "SELECT COUNT(*) FROM runners WHERE pool_id='pool-gh' AND target_run_id IS NULL"
        )
        .await?,
        0
    );
    fleet.finish().await
}

/// A runner that has done its job and is not cleaned up yet takes no other, so it
/// doesn't tie the run's next job to its platform, whose machine it still fills: the
/// other platform's machine has room, and takes a runner for the job at once (#439).
#[tokio::test]
async fn a_finished_runner_ties_the_runs_next_job_to_no_platform() -> Result<()> {
    let fleet = fleet(1).await?;
    let database = &fleet.setup.app.database;
    sql(database, "UPDATE host_resource_domains SET cpu_millis=1500").await?;
    let (runner, _) = fleet.running().await?;
    let name: String = sqlx::query_scalar("SELECT name FROM runners WHERE id=?")
        .bind(&runner)
        .fetch_one(database)
        .await?;
    job_reported(database, 1000, "in_progress", &name, true).await?;
    job_reported(database, 1000, "completed", &name, true).await?;
    add_platform(database, false, 1500).await?;
    sql(database, &job(1001, 100, 1, &per_run(100))).await?;
    fleet.pass().await?;
    assert_eq!(
        (
            placed_for_the_run(database).await?,
            number(
                database,
                "SELECT COUNT(*) FROM workload_intents WHERE status='queued'"
            )
            .await?
        ),
        (2, 0),
        "(runners a machine has taken for the run, requests that wait)"
    );
    fleet.finish().await
}

/// A full host, so that every second pass is deferred, changes nothing from
/// one pass to the next: no event and no audit entry comes again, whatever
/// kinds of runner the pool is asked for.
#[tokio::test]
async fn twenty_passes_with_every_second_start_deferred_write_nothing_new() -> Result<()> {
    for (what, on, plain_jobs, runs) in [
        ("on, plain and per-run", true, 1, true),
        ("on, per-run only", true, 0, true),
        ("off, plain and per-run", false, 1, true),
        ("plain only", true, 1, false),
    ] {
        let mut extra = pool("ci", 5, 9);
        if plain_jobs > 0 {
            extra += &run(200, "pull_request", "topic");
            extra += &job(2000, 200, 1, LABEL);
        }
        if runs {
            extra += &waiting_run(100, 3, 1);
        }
        let setup = setup(&extra).await?;
        let database = &setup.app.database;
        switch(database, on).await?;
        setup.manager.refuse_docker.store(true, Ordering::SeqCst);
        let mut first = None;
        for round in 1..=10 {
            pass(&setup).await?;
            pass(&setup).await?;
            later(database, 1).await?;
            let now = written(database).await?;
            let first = *first.get_or_insert(now);
            assert_eq!(
                now,
                first,
                "{what}: [events, audits, runners, requests] after pass {}",
                round * 2
            );
        }
        let autoscaled = number(
            database,
            "SELECT COUNT(*) FROM audit_events WHERE action='runner_pool.autoscaled'",
        )
        .await?;
        assert!(autoscaled <= 1, "{what}: {autoscaled} autoscale audits");
        setup.finish().await?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// A start that is refused or deferred stops no other platform
// ---------------------------------------------------------------------------

/// The oldest run needs macOS, whose slots are taken. The Linux jobs behind
/// it start in the same pass, as plain ones do.
#[tokio::test]
async fn a_refused_tart_start_does_not_stop_the_docker_jobs_behind_it() -> Result<()> {
    for per in [false, true] {
        let label = |id: i64| {
            if per { per_run(id) } else { LABEL.to_owned() }
        };
        let setup = setup(&format!(
            "{}{}{}{}{}{}",
            two_provider_pool("ci", 5, 9),
            run(100, "pull_request", "topic"),
            job(1000, 100, 5, &format!("{}\",\"macos", label(100))),
            run(101, "pull_request", "topic"),
            job(1010, 101, 3, &format!("{}\",\"linux", label(101))),
            job(1011, 101, 3, &format!("{}\",\"linux", label(101))),
        ))
        .await?;
        switch(&setup.app.database, true).await?;
        setup.manager.refuse_tart.store(true, Ordering::SeqCst);
        pass(&setup).await?;
        assert_eq!(setup.manager.starts("docker").len(), 2, "per-run: {per}");
        setup.finish().await?;
    }
    Ok(())
}

/// The oldest run needs macOS while another pool's Tart start runs, so its
/// own start is held back. The Linux jobs behind it start all the same.
#[tokio::test]
async fn a_held_back_tart_start_does_not_stop_the_docker_jobs_behind_it() -> Result<()> {
    let setup = setup(&format!(
        "UPDATE runner_pools SET desired_count=1 WHERE id='pool-mac';
         {}{}{}{}{}{}",
        two_provider_pool("ci", 5, 9),
        run(100, "pull_request", "topic"),
        job_on(1000, 100, 5, "macos"),
        run(101, "pull_request", "topic"),
        job_on(1010, 101, 3, "linux"),
        job_on(1011, 101, 3, "linux"),
    ))
    .await?;
    switch(&setup.app.database, true).await?;
    pass(&setup).await?;
    assert!(setup.app.tart.claimed(), "the other Tart start runs");
    assert_eq!(setup.manager.starts("docker").len(), 2);
    setup.manager.tart_gate.add_permits(2);
    setup.tart_start_ended().await?;
    setup.finish().await
}

/// A Tart start that ran beside the pass ends deferred, the Mac gone to sleep
/// meanwhile: the pass that records it still starts the Docker jobs that wait.
#[tokio::test]
async fn a_background_tart_start_that_ends_deferred_does_not_stop_the_docker_jobs() -> Result<()> {
    let setup = setup(&format!(
        "{}{}{}",
        two_provider_pool("ci", 5, 9),
        run(100, "pull_request", "topic"),
        job_on(1000, 100, 5, "macos"),
    ))
    .await?;
    let database = &setup.app.database;
    switch(database, true).await?;
    pass(&setup).await?;
    setup.tart_start_reached_manager().await?;
    setup.manager.tart_down.store(true, Ordering::SeqCst);
    setup.manager.tart_gate.add_permits(1);
    setup.tart_start_ended().await?;
    sql(
        database,
        &format!(
            "{}{}{}",
            run(101, "pull_request", "topic"),
            job_on(1010, 101, 3, "linux"),
            job_on(1011, 101, 3, "linux"),
        ),
    )
    .await?;
    pass(&setup).await?;
    assert_eq!(setup.manager.starts("docker").len(), 2);
    setup.finish().await
}

/// With Tart and Docker both refused, the pool says once that it waits.
#[tokio::test]
async fn a_pool_with_everything_refused_says_once_that_it_waits() -> Result<()> {
    let setup = setup(&format!(
        "{}{}{}{}{}",
        two_provider_pool("ci", 5, 9),
        run(100, "pull_request", "topic"),
        job_on(1000, 100, 5, "macos"),
        run(101, "pull_request", "topic"),
        job_on(1010, 101, 3, "linux"),
    ))
    .await?;
    let database = &setup.app.database;
    switch(database, true).await?;
    setup.manager.refuse_tart.store(true, Ordering::SeqCst);
    setup.manager.refuse_docker.store(true, Ordering::SeqCst);
    for _ in 0..20 {
        pass(&setup).await?;
        later(database, 1).await?;
    }
    assert_eq!(
        number(
            database,
            "SELECT COUNT(*) FROM runner_events WHERE pool_id='ci' AND event='Runner provisioning waiting'"
        )
        .await?,
        1
    );
    setup.finish().await
}

// ---------------------------------------------------------------------------
// An open circuit is still tried
// ---------------------------------------------------------------------------

/// Two pools carry one label: one is full, the other's circuit is open. When
/// its wait is over, the open pool makes one attempt for the run's job, and
/// none before. A failed attempt waits again.
#[tokio::test]
async fn an_open_circuit_is_tried_once_when_its_wait_is_over() -> Result<()> {
    for (open, full) in [("first", "second"), ("second", "first")] {
        for fails in [false, true] {
            let what = format!("the {open} pool's circuit is open, the start fails: {fails}");
            let retry_at = now_millis() + 15 * MINUTE;
            let setup = setup(&format!(
                "{}{}{}{}
                 INSERT INTO runners (id,pool_id,name,status,busy,created_at,updated_at) VALUES ('b','{full}','b','busy',1,1,1);
                 UPDATE runner_pools SET max_count=1,desired_count=1 WHERE id='{full}';
                 UPDATE runner_pools SET provision_circuit_open=1,provision_failure_count=3,provision_retry_at={retry_at},state='blocked' WHERE id='{open}';",
                pool("first", 5, 9),
                pool("second", 5, 10),
                run(100, "pull_request", "topic"),
                job(1000, 100, 5, &per_run(100)),
            ))
            .await?;
            let database = &setup.app.database;
            switch(database, true).await?;
            setup.manager.docker_fails.store(fails, Ordering::SeqCst);
            pass(&setup).await?;
            later(database, 7).await?;
            pass(&setup).await?;
            assert!(
                setup.manager.starts("docker").is_empty(),
                "{what}: tried before the wait was over"
            );
            later(database, 9).await?;
            for _ in 0..3 {
                pass(&setup).await?;
            }
            assert_eq!(setup.manager.starts("docker"), [open], "{what}");
            let still_open = number(
                database,
                &format!("SELECT provision_circuit_open FROM runner_pools WHERE id='{open}'"),
            )
            .await?;
            assert_eq!(still_open, i64::from(fails), "{what}");
            setup.finish().await?;
        }
    }
    Ok(())
}

/// An open circuit with no retry time is due, whatever the pool's state says:
/// while the other pools are full, the next pass tries it once, also when a
/// full pool is the job's first choice.
#[tokio::test]
async fn an_open_circuit_without_a_retry_time_is_tried_for_a_per_run_job() -> Result<()> {
    let mut wrong = Vec::new();
    for (state, open, full) in [
        ("blocked", "first", "second"),
        ("blocked", "second", "first"),
        ("scaling", "second", "first"),
        ("active", "second", "first"),
        ("waiting", "second", "first"),
    ] {
        let setup = setup(&format!(
            "{}{}{}{}
             INSERT INTO runners (id,pool_id,name,status,busy,created_at,updated_at) VALUES ('b','{full}','b','busy',1,1,1);
             UPDATE runner_pools SET max_count=1,desired_count=1 WHERE id='{full}';
             UPDATE runner_pools SET provision_circuit_open=1,provision_failure_count=3,provision_retry_at=NULL,state='{state}' WHERE id='{open}';",
            pool("first", 5, 9),
            pool("second", 5, 10),
            run(100, "pull_request", "topic"),
            job(1000, 100, 5, &per_run(100)),
        ))
        .await?;
        switch(&setup.app.database, true).await?;
        pass(&setup).await?;
        let started = setup.manager.starts("docker");
        if started != [open] {
            wrong.push(format!(
                "the {open} pool's circuit open, state {state}: started {started:?}"
            ));
        }
        setup.finish().await?;
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    Ok(())
}

// ---------------------------------------------------------------------------
// A machine that says nothing
// ---------------------------------------------------------------------------

/// A per-run runner on a machine that stopped answering covers its run for ten
/// minutes, preparing or running, and no longer: then another pool starts one
/// runner for the job, and only one, also when the silent runner fills its own
/// pool's maximum.
#[tokio::test]
async fn a_silent_machine_holds_its_run_for_ten_minutes_only() -> Result<()> {
    for state in ["preparing", "running"] {
        for first_max in [5, 1] {
            let what = format!("{state}, the first pool's maximum {first_max}");
            let fleet = fleet(1).await?;
            let setup = &fleet.setup;
            let database = &setup.app.database;
            sql(
                database,
                &format!("UPDATE runner_pools SET max_count={first_max} WHERE id='pool-gh'"),
            )
            .await?;
            if state == "running" {
                fleet.running().await?;
            } else {
                fleet.pass().await?;
            }
            assert_eq!(
                rows_in_service(database, "pool-gh", Some(100)).await?,
                1,
                "{what}"
            );
            sql(database, &pool("ci", 5, 99)).await?;
            switch(database, true).await?;

            last_heard(database, HOST, 9).await?;
            pass(setup).await?;
            pass(setup).await?;
            assert_eq!(
                rows_in_service(database, "ci", Some(100)).await?,
                0,
                "{what}: given up before ten minutes"
            );
            last_heard(database, HOST, 11).await?;
            for round in 1..=4 {
                pass(setup).await?;
                assert_eq!(
                    rows_in_service(database, "ci", Some(100)).await?,
                    1,
                    "{what}: pass {round} after the limit"
                );
            }
            fleet.finish().await?;
        }
    }
    Ok(())
}

/// The same within one pool: the runner on the silent machine neither covers
/// the job nor keeps it to its own platform, so another platform of the pool
/// starts one.
#[tokio::test]
async fn a_silent_machines_job_goes_to_another_platform_of_its_pool() -> Result<()> {
    let fleet = fleet(1).await?;
    let database = &fleet.setup.app.database;
    fleet.running().await?;
    add_platform(database, false, 8000).await?;
    last_heard(database, HOST, 11).await?;
    for _ in 0..3 {
        heard(database, SECOND_HOST).await?;
        pass(&fleet.setup).await?;
    }
    assert_eq!(
        number(
            database,
            &format!("SELECT COUNT(*) FROM workload_placements WHERE host_id='{SECOND_HOST}'")
        )
        .await?,
        1
    );
    fleet.finish().await
}

/// A request that only waits for a machine, in a pool that is then paused or
/// whose machines go offline, is withdrawn: its run is served elsewhere at
/// once.
#[tokio::test]
async fn a_queued_request_that_cannot_be_placed_frees_its_run_at_once() -> Result<()> {
    for why in ["the pool is paused", "its machines are offline"] {
        let fleet = fleet(1).await?;
        let setup = &fleet.setup;
        let database = &setup.app.database;
        sql(database, "UPDATE host_resource_domains SET cpu_millis=0").await?;
        fleet.pass().await?;
        assert_eq!(
            number(
                database,
                "SELECT COUNT(*) FROM workload_intents WHERE status='queued'"
            )
            .await?,
            1,
            "{why}: the setup"
        );
        sql(database, &pool("ci", 5, 99)).await?;
        switch(database, true).await?;
        if why == "the pool is paused" {
            sql(
                database,
                "UPDATE runner_pools SET paused=1 WHERE id='pool-gh'",
            )
            .await?;
        } else {
            last_heard(database, HOST, 2).await?;
        }
        pass(setup).await?;
        pass(setup).await?;
        assert_eq!(
            rows_in_service(database, "ci", Some(100)).await?,
            1,
            "{why}"
        );
        assert_eq!(
            number(
                database,
                "SELECT COUNT(*) FROM workload_intents WHERE status='queued'"
            )
            .await?,
            0,
            "{why}: the request can still be placed later"
        );
        fleet.finish().await?;
    }
    Ok(())
}

/// The runner of a silent machine keeps its place in its own pool and its
/// machine's budget while another pool serves the job. When the machine comes
/// back, a runner with nothing to do is removed and deregistered; one that was
/// given a job meanwhile is left alone.
#[tokio::test]
async fn a_silent_machines_late_runner_keeps_its_place_and_is_removed_when_the_machine_returns_with_nothing_to_do()
-> Result<()> {
    for took_job in [false, true] {
        let what = format!("it took a job: {took_job}");
        let fleet = fleet(1).await?;
        let setup = &fleet.setup;
        let database = &setup.app.database;
        sql(
            database,
            "UPDATE runner_pools SET max_count=1 WHERE id='pool-gh';
             UPDATE host_resource_domains SET cpu_millis=1000",
        )
        .await?;
        fleet.pass().await?;
        let (late, placement) = fleet.newest().await?;
        // Run 101 asks for a label only `pool-gh` has, so it shows whether
        // that pool has a place.
        sql(
            database,
            &format!(
                "{} UPDATE runner_pools SET labels='[\"{LABEL}\"]' WHERE id='ci';{}{}",
                pool("ci", 5, 99),
                run(101, "pull_request", "topic"),
                job(1010, 101, 1, "shared--run-101"),
            ),
        )
        .await?;
        switch(database, true).await?;
        let holds_one_place = async |when: &str| -> Result<()> {
            assert_eq!(
                number(
                    database,
                    "SELECT COUNT(*) FROM runners WHERE pool_id='pool-gh' AND deleted_at IS NULL"
                )
                .await?,
                1,
                "{what}, {when}: the pool's maximum is one"
            );
            assert!(
                number(
                    database,
                    "SELECT COALESCE(SUM(cpu_millis),0) FROM capacity_allocations WHERE state!='released'"
                )
                .await?
                    <= 1000,
                "{what}, {when}: the machine's budget"
            );
            Ok(())
        };

        last_heard(database, HOST, 11).await?;
        for _ in 0..2 {
            pass(setup).await?;
            holds_one_place("silent").await?;
        }
        assert_eq!(
            rows_in_service(database, "ci", Some(100)).await?,
            1,
            "{what}: another pool serves the job"
        );

        // The machine returns, and finishes the start it was asked for.
        heard(database, HOST).await?;
        fleet.prepared(placement).await?;
        fleet.pass().await?;
        holds_one_place("back, registering").await?;
        fleet.started(placement).await?;
        fleet.pass().await?;
        holds_one_place("back, online").await?;
        let accepted = setup.github_registrations.accepted();
        let mut late_name = None;
        let mut other_name = None;
        for registration in &accepted {
            if row(database, registration).await?.id == late {
                late_name = Some(registration.clone());
            } else {
                other_name = Some(registration.name.clone());
            }
        }
        let late_runner = late_name.context("the late runner's registration")?;
        let taker = if took_job {
            late_runner.name.clone()
        } else {
            other_name.context("the other pool's runner")?
        };
        sqlx::query("UPDATE workflow_jobs SET status='in_progress',runner_name=?,started_at=?,updated_at=? WHERE id=1000")
            .bind(&taker)
            .bind(now_millis())
            .bind(now_millis())
            .execute(database)
            .await?;
        later(database, PAST_GRACE).await?;
        fleet.pass().await?;
        fleet.pass().await?;

        let row = row(database, &late_runner).await?;
        let removals = setup
            .github_removals
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let github = row.github_runner_id.context("its GitHub id")?;
        let deregistered = removals.contains(&format!("/orgs/octo-org/actions/runners/{github}"));
        if took_job {
            assert!(!row.deleted && !deregistered, "{what}: it was removed");
        } else {
            assert!(
                row.deleted && deregistered,
                "{what}: still {} ({removals:?})",
                row.status
            );
        }
        fleet.finish().await?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Requests no machine can take
// ---------------------------------------------------------------------------

/// A merge queue run that arrives while an older ordinary run waits for a
/// machine gets the machine's next start.
#[tokio::test]
async fn a_merge_queue_run_gets_the_next_machine_start() -> Result<()> {
    let fleet = fleet(3).await?;
    let database = &fleet.setup.app.database;
    fleet.pass().await?;
    let (_, placement) = fleet.newest().await?;
    sql(
        database,
        &format!(
            "{}{}",
            run(104, "merge_group", "gh-readonly-queue/main/pr-2-abc"),
            job(1040, 104, 1, &per_run(104))
        ),
    )
    .await?;
    fleet.pass().await?;
    fleet.prepared(placement).await?;
    fleet.pass().await?;
    fleet.started(placement).await?;
    fleet.pass().await?;
    let next: Option<i64> = sqlx::query_scalar(
        "SELECT r.target_run_id FROM workload_placements p JOIN runners r ON r.id=p.workload_id
          ORDER BY p.created_at,p.rowid LIMIT 1 OFFSET 1",
    )
    .fetch_one(database)
    .await?;
    assert_eq!(next, Some(104));
    fleet.finish().await
}

/// Six older macOS jobs that no Mac can take now (none is there, or it is
/// full) hold no place against a Linux run, and nothing new is written for
/// them however many passes follow.
#[tokio::test]
async fn jobs_no_mac_can_take_hold_no_place_against_linux_jobs() -> Result<()> {
    for full in [false, true] {
        let what = if full { "a full Mac" } else { "no Mac online" };
        let jobs = (0..6)
            .map(|index| job_on(1000 + index, 100, 30, "macos"))
            .collect::<String>();
        let fleet = Fleet::github_autoscaling(&format!(
            "{REPOSITORIES}{}{jobs}{}{}",
            run(100, "pull_request", "topic"),
            run(101, "pull_request", "topic"),
            job_on(1010, 101, 20, "linux"),
        ))
        .await?;
        let database = &fleet.setup.app.database;
        switch(database, true).await?;
        if full {
            add_platform(database, true, 0).await?;
        } else {
            add_platform_profile(database, "tart_vm", "macos", "'base'").await?;
        }
        let round = async || -> Result<()> {
            if full {
                heard(database, SECOND_HOST).await?;
            }
            fleet.pass().await
        };
        round().await?;
        round().await?;
        assert_eq!(
            number(
                database,
                "SELECT COUNT(*) FROM workload_placements p JOIN runners r ON r.id=p.workload_id WHERE r.target_run_id=101"
            )
            .await?,
            1,
            "{what}: the Linux job got no runner"
        );
        let before = written(database).await?;
        for _ in 0..20 {
            round().await?;
        }
        assert_eq!(written(database).await?, before, "{what}: written again");
        fleet.finish().await?;
    }
    Ok(())
}

/// A warm Linux runner is not given up for a macOS job no Mac can take.
#[tokio::test]
async fn a_job_no_mac_can_take_evicts_no_warm_linux_runner() -> Result<()> {
    for full in [false, true] {
        let what = if full { "a full Mac" } else { "no Mac online" };
        let fleet = Fleet::github_autoscaling(&format!(
            "{REPOSITORIES} UPDATE runner_pools SET min_count=1,desired_count=1 WHERE id='pool-gh';"
        ))
        .await?;
        let database = &fleet.setup.app.database;
        switch(database, true).await?;
        if full {
            add_platform(database, true, 0).await?;
        } else {
            add_platform_profile(database, "tart_vm", "macos", "'base'").await?;
        }
        let (runner, _) = fleet.running().await?;
        fleet.pass().await?;
        later(database, 5).await?;
        seen_listening(&fleet.setup).await?;
        sql(
            database,
            &format!(
                "{}{}",
                run(100, "pull_request", "topic"),
                job_on(1000, 100, 5, "macos")
            ),
        )
        .await?;
        for round in 1..=3 {
            if full {
                heard(database, SECOND_HOST).await?;
            }
            fleet.pass().await?;
            let status: (String, bool) =
                sqlx::query_as("SELECT status,deleted_at IS NOT NULL FROM runners WHERE id=?")
                    .bind(&runner)
                    .fetch_one(database)
                    .await?;
            assert_eq!(status, ("online".to_owned(), false), "{what}, pass {round}");
        }
        fleet.finish().await?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// A full pool and a run the pool can't serve now
// ---------------------------------------------------------------------------

/// A pool of one place whose Mac is out of reach: the older macOS run takes no
/// place, so the Linux job behind it is started, plain or per-run.
#[tokio::test]
async fn a_run_for_an_unreachable_mac_takes_no_place_from_the_job_behind_it() -> Result<()> {
    for on in [true, false] {
        for per in [false, true] {
            let what = format!("setting on: {on}, the younger job per-run: {per}");
            let younger = if per { per_run(101) } else { LABEL.to_owned() };
            let setup = setup(&format!(
                "{}{}{}{}{}",
                two_provider_pool("ci", 1, 9),
                run(100, "pull_request", "topic"),
                job_on(1000, 100, 5, "macos"),
                run(101, "pull_request", "topic"),
                job(1010, 101, 3, &format!("{younger}\",\"linux")),
            ))
            .await?;
            switch(&setup.app.database, on).await?;
            setup.manager.tart_down.store(true, Ordering::SeqCst);
            for _ in 0..3 {
                pass(&setup).await?;
            }
            assert_eq!(registered(&setup), [per.then_some(101)], "{what}");
            setup.finish().await?;
        }
    }
    Ok(())
}

/// A full pool keeps its warm runner while the only run waiting can't start,
/// its Mac out of reach, and gives it up for a Linux run that can.
#[tokio::test]
async fn a_warm_runner_is_given_up_only_for_a_run_that_can_start() -> Result<()> {
    let setup = setup(&format!(
        "{} UPDATE runner_pools SET min_count=1,desired_count=1 WHERE id='ci';",
        two_provider_pool("ci", 1, 9),
    ))
    .await?;
    let database = &setup.app.database;
    switch(database, true).await?;
    pass(&setup).await?;
    assert_eq!(registered(&setup), [None], "the pool's minimum");
    later(database, PAST_GRACE).await?;
    setup.manager.tart_down.store(true, Ordering::SeqCst);
    sql(
        database,
        &format!(
            "{}{}",
            run(100, "pull_request", "topic"),
            job_on(1000, 100, 5, "macos")
        ),
    )
    .await?;
    for round in 1..=4 {
        pass(&setup).await?;
        assert_eq!(warm(&setup).await?, 1, "pass {round}");
    }
    sql(
        database,
        &format!(
            "{}{}",
            run(101, "pull_request", "topic"),
            job_on(1010, 101, 3, "linux")
        ),
    )
    .await?;
    pass(&setup).await?;
    pass(&setup).await?;
    assert_eq!(in_service(&setup).await?, BTreeMap::from([(Some(101), 1)]));
    setup.finish().await
}

/// The same while another pool's Tart start runs: the warm runner stays, and
/// goes once the Mac is free.
#[tokio::test]
async fn a_warm_runner_stays_while_another_tart_start_runs() -> Result<()> {
    let setup = setup(&format!(
        "{} UPDATE runner_pools SET min_count=1,desired_count=1 WHERE id='ci';",
        two_provider_pool("ci", 1, 9),
    ))
    .await?;
    let database = &setup.app.database;
    switch(database, true).await?;
    pass(&setup).await?;
    later(database, PAST_GRACE).await?;
    sql(
        database,
        &format!(
            "UPDATE runner_pools SET desired_count=1 WHERE id='pool-mac';{}{}",
            run(100, "pull_request", "topic"),
            job_on(1000, 100, 5, "macos")
        ),
    )
    .await?;
    for round in 1..=2 {
        pass(&setup).await?;
        // The pool's own: `pool-mac`'s runner is a plain one too.
        assert_eq!(
            rows_in_service(database, "ci", None).await?,
            1,
            "pass {round}, the Mac busy"
        );
    }
    setup.manager.tart_gate.add_permits(2);
    setup.tart_start_ended().await?;
    pass(&setup).await?;
    setup.tart_start_ended().await?;
    assert!(
        registered(&setup).contains(&Some(100)),
        "the run got no runner once the Mac was free"
    );
    setup.finish().await
}

/// The same while other software holds every VM slot of the Mac: the warm
/// runner stays for as long as that lasts, past the grace period too, and goes
/// once a slot is free.
#[tokio::test]
async fn a_warm_runner_stays_while_every_slot_of_the_mac_is_taken() -> Result<()> {
    let setup = setup(&format!(
        "{} UPDATE runner_pools SET min_count=1,desired_count=1 WHERE id='ci';",
        two_provider_pool("ci", 1, 9),
    ))
    .await?;
    let database = &setup.app.database;
    switch(database, true).await?;
    pass(&setup).await?;
    assert_eq!(registered(&setup), [None], "the pool's minimum");
    setup.manager.refuse_tart.store(true, Ordering::SeqCst);
    sql(
        database,
        &format!(
            "{}{}",
            run(100, "pull_request", "topic"),
            job_on(1000, 100, 5, "macos")
        ),
    )
    .await?;
    for round in 1..=6 {
        later(database, 3).await?;
        pass(&setup).await?;
        assert_eq!(
            (warm(&setup).await?, setup.manager.starts("docker").len()),
            (1, 1),
            "pass {round}: (warm runners in service, Docker runners started so far)"
        );
    }
    setup.manager.refuse_tart.store(false, Ordering::SeqCst);
    setup.manager.tart_gate.add_permits(1);
    for _ in 0..2 {
        pass(&setup).await?;
        setup.tart_start_ended().await?;
    }
    assert_eq!(
        in_service(&setup).await?,
        BTreeMap::from([(Some(100), 1)]),
        "a slot is free: the run's runner has the pool's place"
    );
    setup.finish().await
}

/// A pool whose only host provider is a Mac out of reach, with a platform for
/// Linux that takes machines first: the older macOS run does not defer the whole pool.
#[tokio::test]
async fn an_unreachable_mac_does_not_stop_the_pools_machine_runs() -> Result<()> {
    let fleet = Fleet::github_autoscaling(&format!(
        "{REPOSITORIES}{}{}{}{}
         UPDATE runner_pools SET provider='tart',providers='[\"tart\"]',tart_image='base' WHERE id='pool-gh';
         UPDATE pool_execution_profiles SET placement='machines_first' WHERE pool_id='pool-gh';",
        run(100, "pull_request", "topic"),
        job_on(1000, 100, 5, "macos"),
        run(101, "pull_request", "topic"),
        job_on(1010, 101, 3, "linux"),
    ))
    .await?;
    let database = &fleet.setup.app.database;
    switch(database, true).await?;
    fleet.setup.manager.tart_down.store(true, Ordering::SeqCst);
    fleet.pass().await?;
    fleet.pass().await?;
    assert_eq!(rows_in_service(database, "pool-gh", Some(101)).await?, 1);
    fleet.finish().await
}

// ---------------------------------------------------------------------------
// The limits of a pool and of a machine
// ---------------------------------------------------------------------------

/// Six plain jobs and six jobs of one run wait.
fn more_than_fits() -> String {
    let plain = (0..6)
        .map(|index| job(2000 + index, 200, 1, LABEL))
        .collect::<String>();
    format!(
        "{}{plain}{}",
        run(200, "pull_request", "topic"),
        waiting_run(100, 6, 2)
    )
}

/// A pool's runners together, plain, per-run and `starting`, never exceed its
/// maximum, nor a machine's budget: over repeated passes, with two passes at
/// once, with the plain runners already at the maximum when the run arrives,
/// and on machines that have room for less or for more than the pool may have.
/// Counted after every pass. A start request that only waits for a machine is
/// no runner yet: it holds nothing, and is not counted.
#[tokio::test]
async fn plain_per_run_and_starting_runners_together_never_exceed_the_pool_maximum_or_the_machine_budget()
-> Result<()> {
    // Odd: two passes that go in pairs would fill an even maximum exactly, with
    // or without the guard in the insert.
    const MAX: i64 = 3;
    for case in [
        "repeated passes",
        "plain runners at the maximum first",
        "two passes at once",
    ] {
        let at_maximum = case == "plain runners at the maximum first";
        let setup = setup(&pool("ci", MAX, 9)).await?;
        let database = &setup.app.database;
        switch(database, true).await?;
        if at_maximum {
            sql(
                database,
                &format!("UPDATE runner_pools SET min_count={MAX},desired_count={MAX}"),
            )
            .await?;
            pass(&setup).await?;
        }
        sql(database, &more_than_fits()).await?;
        let other = setup.second_reconciler().await?;
        for round in 1..=6 {
            if case == "two passes at once" {
                *setup
                    .manager
                    .admissions_meet
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) =
                    Some(Arc::new(tokio::sync::Barrier::new(2)));
                tokio::time::timeout(PASS_LIMIT * 3, async {
                    tokio::join!(run_pass(&setup.app), run_pass(&other))
                })
                .await?;
            } else {
                pass(&setup).await?;
            }
            let runners = number(
                database,
                "SELECT COUNT(*) FROM runners WHERE pool_id='ci' AND deleted_at IS NULL
                    AND status IN ('starting','online','idle','busy','paused','stopped')",
            )
            .await?;
            assert!(runners <= MAX, "{case}, pass {round}: {runners} runners");
            later(database, 1).await?;
        }
        other.database.close().await;
        setup.finish().await?;
    }

    for (case, pool_max, machine_millis, limit) in [
        ("machines with room for less than the pool", 5, 1000, 2),
        ("machines with room for more than the pool", 3, 8000, 3),
    ] {
        let fleet =
            Fleet::github_autoscaling(&format!("{REPOSITORIES}{}", more_than_fits())).await?;
        let database = &fleet.setup.app.database;
        switch(database, true).await?;
        sql(
            database,
            &format!("UPDATE runner_pools SET max_count={pool_max} WHERE id='pool-gh'"),
        )
        .await?;
        add_platform(database, false, machine_millis).await?;
        sql(
            database,
            &format!("UPDATE host_resource_domains SET cpu_millis={machine_millis}"),
        )
        .await?;
        for round in 1..=12 {
            heard(database, SECOND_HOST).await?;
            fleet.pass().await?;
            let held = number(
                database,
                "SELECT COUNT(*) FROM runners r WHERE r.pool_id='pool-gh' AND r.deleted_at IS NULL
                    AND r.status IN ('starting','online','idle','busy','paused','stopped')
                    AND NOT EXISTS (SELECT 1 FROM workload_intents i WHERE i.workload_id=r.id AND i.status='queued')",
            )
            .await?;
            assert!(held <= limit, "{case}, pass {round}: {held} runners");
            let over = number(
                database,
                "SELECT COUNT(*) FROM host_resource_domains d WHERE d.cpu_millis <
                    (SELECT COALESCE(SUM(a.cpu_millis),0) FROM capacity_allocations a
                      WHERE a.host_id=d.host_id AND a.domain_id=d.id AND a.state!='released')
                  OR d.memory_mib <
                    (SELECT COALESCE(SUM(a.memory_mib),0) FROM capacity_allocations a
                      WHERE a.host_id=d.host_id AND a.domain_id=d.id AND a.state!='released')",
            )
            .await?;
            assert_eq!(over, 0, "{case}, pass {round}: a machine over its budget");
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
        }
        fleet.finish().await?;
    }
    Ok(())
}

/// Two passes really running at once, in a pool with plain runners only, never
/// take it past its maximum: both can see the last place, and only the insert
/// can keep one of them from it.
#[tokio::test]
async fn two_passes_at_once_never_exceed_a_plain_pools_maximum() -> Result<()> {
    const MAX: i64 = 3;
    let jobs = (0..6)
        .map(|index| job(2000 + index, 200, 1, LABEL))
        .collect::<String>();
    let setup = setup(&format!(
        "{}{}{jobs}",
        pool("ci", MAX, 9),
        run(200, "pull_request", "topic")
    ))
    .await?;
    let database = &setup.app.database;
    switch(database, true).await?;
    let other = setup.second_reconciler().await?;
    for round in 1..=4 {
        *setup
            .manager
            .admissions_meet
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some(Arc::new(tokio::sync::Barrier::new(2)));
        tokio::time::timeout(PASS_LIMIT * 3, async {
            tokio::join!(run_pass(&setup.app), run_pass(&other))
        })
        .await?;
        assert_eq!(
            rows_in_service(database, "ci", None).await?,
            MAX,
            "pass {round}"
        );
        later(database, 1).await?;
    }
    other.database.close().await;
    setup.finish().await
}

// ---------------------------------------------------------------------------
// Pools without per-run labels keep the eviction and idle rules they had
// ---------------------------------------------------------------------------

/// `pool-gh` keeping `kept` plain runners, at most `max`, with `running` of
/// them up and idle on the machine, long enough to be evicted.
pub(super) async fn warm_fleet(
    kept: i64,
    max: i64,
    running: usize,
) -> Result<(Fleet, Vec<String>)> {
    let fleet = Fleet::github_autoscaling(&format!(
        "{REPOSITORIES} UPDATE runner_pools SET min_count={kept},desired_count={kept},max_count={max} WHERE id='pool-gh';"
    ))
    .await?;
    let mut runners = Vec::new();
    for _ in 0..running {
        runners.push(fleet.running().await?.0);
    }
    Ok((fleet, runners))
}

pub(super) async fn removed(database: &SqlitePool, runner: &str) -> Result<bool> {
    Ok(
        sqlx::query_scalar("SELECT deleted_at IS NOT NULL FROM runners WHERE id=?")
            .bind(runner)
            .fetch_one(database)
            .await?,
    )
}

/// Why the pool's start requests that still wait do so.
pub(super) async fn waiting_for(database: &SqlitePool, pool: &str) -> Result<Vec<Option<String>>> {
    Ok(sqlx::query_scalar(
        "SELECT reason_code FROM workload_intents WHERE pool_id=? AND status='queued'",
    )
    .bind(pool)
    .fetch_all(database)
    .await?)
}

/// Runners idle past the pool's idle timeout still go, down to its minimum.
#[tokio::test]
async fn the_idle_timeout_still_lowers_a_pool_to_its_minimum() -> Result<()> {
    let (fleet, runners) = warm_fleet(2, 5, 2).await?;
    let database = &fleet.setup.app.database;
    sql(
        database,
        "UPDATE runner_pools SET min_count=1,idle_timeout_minutes=30 WHERE id='pool-gh'",
    )
    .await?;
    later(database, 31).await?;
    fleet.pass().await?;
    fleet.pass().await?;
    let mut left = 0;
    for runner in &runners {
        left += i32::from(!removed(database, runner).await?);
    }
    assert_eq!(left, 1);
    fleet.finish().await
}
