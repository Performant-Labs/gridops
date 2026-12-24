//! Runners on silent machines (#409), one rule: a runner covers its run only
//! while `GridOps` can still hear of it; it holds its pool's place and its
//! machine's budget until the machine proves it gone; and a place that has been
//! unusable for ten minutes attracts no more per-run jobs.
//!
//! Whole reconciler passes on the real database file. `pool-gh` has at most one
//! runner and a second machine, so it is still a pool that can be asked when
//! its first machine says nothing. `ci` is another pool for the same label, on
//! the built-in host.

use gridops_core::fleet::placement;

use super::blocked_starts::{
    SECOND_HOST, add_platform, heard, last_heard, number, removed, rows_in_service, warm_fleet,
};
use super::*;

/// `pool-gh` with one place and run 100 waiting for it (`plain`: with one
/// plain runner to fill the place instead, and no job yet).
pub(super) async fn one_place(plain: bool) -> Result<Fleet> {
    if !plain {
        let fleet = fleet(1).await?;
        sql(
            &fleet.setup.app.database,
            "UPDATE runner_pools SET max_count=1 WHERE id='pool-gh'",
        )
        .await?;
        return Ok(fleet);
    }
    let fleet = Fleet::github_autoscaling(&format!(
        "{REPOSITORIES} UPDATE runner_pools SET min_count=1,desired_count=1,max_count=1 WHERE id='pool-gh';"
    ))
    .await?;
    switch(&fleet.setup.app.database, true).await?;
    Ok(fleet)
}

/// The pool's runner on the first machine, brought as far as `state`.
async fn bring(fleet: &Fleet, state: &str) -> Result<(String, gridops_core::fleet::PlacementId)> {
    match state {
        "preparing" => {
            fleet.pass().await?;
            fleet.newest().await
        }
        "connecting" => fleet.registered().await,
        _ => fleet.running().await,
    }
}

/// The second machine of `pool-gh`, and the pool `ci` for the same label.
pub(super) async fn add_a_way_out(database: &SqlitePool) -> Result<()> {
    add_platform(database, false, 8000).await?;
    sql(database, &pool("ci", 5, 99)).await?;
    switch(database, true).await
}

/// A pass while the first machine was last heard `minutes` ago and the second
/// one is up.
async fn quiet_pass(fleet: &Fleet, minutes: i64) -> Result<()> {
    let database = &fleet.setup.app.database;
    last_heard(database, HOST, minutes).await?;
    heard(database, SECOND_HOST).await?;
    pass(&fleet.setup).await
}

/// `pool-gh`'s start requests that wait for a machine.
async fn requests(database: &SqlitePool) -> Result<i64> {
    number(
        database,
        "SELECT COUNT(*) FROM workload_intents WHERE pool_id='pool-gh' AND status='queued'",
    )
    .await
}

/// `pool-gh`'s placements nothing has proved gone.
async fn unproven(database: &SqlitePool) -> Result<i64> {
    number(
        database,
        "SELECT COUNT(*) FROM workload_placements p JOIN workload_intents i ON i.id=p.intent_id
          WHERE i.pool_id='pool-gh'
            AND (p.local_absence_proven_at IS NULL OR p.delayed_starts_excluded_at IS NULL)",
    )
    .await
}

/// Starts a new run with one job for its own label.
pub(super) async fn another_run(database: &SqlitePool, run_id: i64, minutes: i64) -> Result<()> {
    sql(
        database,
        &format!(
            "{}{}",
            run(run_id, "pull_request", "topic"),
            job(run_id * 10, run_id, minutes, &per_run(run_id))
        ),
    )
    .await
}

/// A runner on a machine that stopped answering, plain or per-run, preparing,
/// connecting or idle, keeps its pool from the job for ten minutes and no
/// longer: then the other pool starts one runner for it, and only one.
#[tokio::test]
async fn an_idle_or_connecting_runner_on_a_silent_machine_gives_its_run_to_another_pool_after_ten_minutes()
-> Result<()> {
    for plain in [false, true] {
        for state in ["preparing", "connecting", "idle"] {
            let what = format!("a plain runner: {plain}, {state}");
            let fleet = one_place(plain).await?;
            let database = &fleet.setup.app.database;
            bring(&fleet, state).await?;
            add_a_way_out(database).await?;
            if plain {
                sql(
                    database,
                    "UPDATE runner_pools SET min_count=0 WHERE id='pool-gh'",
                )
                .await?;
                another_run(database, 100, 1).await?;
            }
            for _ in 0..2 {
                quiet_pass(&fleet, 9).await?;
            }
            assert_eq!(
                rows_in_service(database, "ci", Some(100)).await?,
                0,
                "{what}: given up before ten minutes"
            );
            for round in 1..=3 {
                quiet_pass(&fleet, 11).await?;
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

/// A warm runner on a machine that is only out of reach is not given up for a
/// run: removing it frees nothing while the machine can't prove it gone.
#[tokio::test]
async fn an_idle_plain_runner_is_not_given_up_for_a_run_while_its_machine_is_out_of_reach()
-> Result<()> {
    let fleet = one_place(true).await?;
    let database = &fleet.setup.app.database;
    let (warm_runner, _) = fleet.running().await?;
    add_a_way_out(database).await?;
    sql(
        database,
        "UPDATE runner_pools SET min_count=0 WHERE id='pool-gh'",
    )
    .await?;
    later(database, 5).await?;
    seen_listening(&fleet.setup).await?;
    another_run(database, 100, 1).await?;
    // After one minute the machine still has its work authority: only the 45
    // seconds keep the runner.
    for minutes in [1, 2, 11] {
        for round in 1..=3 {
            quiet_pass(&fleet, minutes).await?;
            assert!(
                !removed(database, &warm_runner).await?,
                "silent {minutes} minutes, pass {round}: the warm runner was removed"
            );
        }
        assert_eq!(
            rows_in_service(database, "ci", Some(100)).await?,
            i64::from(minutes > 10),
            "silent {minutes} minutes"
        );
    }
    fleet.finish().await
}

/// A per-run runner whose row is removed just before its machine falls silent,
/// or during the silence, still holds its place: the next run goes to the other
/// pool, with no request left behind.
#[tokio::test]
async fn a_runner_removed_just_before_or_during_the_silence_keeps_its_place() -> Result<()> {
    for during in [false, true] {
        let what = format!("removed during the silence: {during}");
        let fleet = one_place(false).await?;
        let database = &fleet.setup.app.database;
        let (runner, _) = fleet.running().await?;
        add_a_way_out(database).await?;
        cancel(database, 1000).await?;
        later(database, PAST_GRACE).await?;
        if during {
            quiet_pass(&fleet, 3).await?;
        } else {
            fleet.pass().await?;
            assert!(removed(database, &runner).await?, "{what}: the setup");
        }
        quiet_pass(&fleet, 11).await?;
        another_run(database, 101, 1).await?;
        for round in 1..=3 {
            quiet_pass(&fleet, 11).await?;
            assert_eq!(
                (
                    rows_in_service(database, "ci", Some(101)).await?,
                    rows_in_service(database, "pool-gh", Some(101)).await?,
                    requests(database).await?
                ),
                (1, 0, 0),
                "{what}, pass {round}: (the other pool's runners, the pool's own, its requests)"
            );
        }
        fleet.finish().await?;
    }
    Ok(())
}

/// A start the machine never confirmed keeps its place, on a silent machine, on
/// one whose agent is too old to clean by placement, and on a paused one. It
/// blocks its run nowhere: once the place has been unusable for ten minutes the
/// other pool serves the job, and no request is left that nothing can admit.
#[tokio::test]
async fn an_unconfirmed_start_keeps_its_place_and_blocks_no_run() -> Result<()> {
    for why in [
        "the machine is silent",
        "the machine is online, its agent old",
        "the machine is paused and sends heartbeats",
    ] {
        let fleet = one_place(false).await?;
        let database = &fleet.setup.app.database;
        let (runner, placed) = fleet.registered().await?;
        add_a_way_out(database).await?;
        if why == "the machine is paused and sends heartbeats" {
            sql(
                database,
                &format!("UPDATE fleet_hosts SET lifecycle_state='paused' WHERE id='{HOST}'"),
            )
            .await?;
        }
        // As the pass does five minutes after the start command went out.
        placement::set_state(database, placed, "starting", "uncertain").await?;
        let silent = why == "the machine is silent";
        let heard_ago = if silent { 11 } else { 0 };
        for _ in 0..3 {
            quiet_pass(&fleet, heard_ago).await?;
        }
        assert_eq!(
            number(
                database,
                &format!(
                    "SELECT status='failed' OR deleted_at IS NOT NULL FROM runners WHERE id='{runner}'"
                )
            )
            .await?,
            1,
            "{why}: the setup"
        );
        if !silent {
            assert_eq!(
                (
                    rows_in_service(database, "ci", Some(100)).await?,
                    requests(database).await?
                ),
                (0, 0),
                "{why}, the place is still on its way back: (runners elsewhere, requests)"
            );
            later(database, 11).await?;
        }
        for _ in 0..3 {
            quiet_pass(&fleet, heard_ago).await?;
        }
        assert_eq!(
            (
                rows_in_service(database, "ci", Some(100)).await?,
                rows_in_service(database, "pool-gh", Some(100)).await?,
                requests(database).await?
            ),
            (1, 0, 0),
            "{why}: (the other pool's runners, the pool's own, its requests)"
        );
        fleet.finish().await?;
    }
    Ok(())
}

/// A runner nothing has proved gone keeps the built-in host from starting one
/// in its place, one minute, six and eleven after its row left service. A
/// per-run runner's place is kept from plain starts too; a plain runner's only
/// from runs. Once the machine has proved it gone, the built-in host starts.
#[tokio::test]
async fn the_built_in_host_never_takes_the_place_of_a_runner_not_proven_gone() -> Result<()> {
    let mut wrong = Vec::new();
    for (old_is_plain, next_is_plain) in [(false, false), (false, true), (true, false)] {
        for left in ["removed", "failed"] {
            for minutes in [1, 6, 11, 0] {
                // 0: the control, where the machine has proved the runner gone.
                let proven = minutes == 0;
                let what = format!(
                    "old runner plain: {old_is_plain}, next job plain: {next_is_plain}, row {left} {minutes} min ago"
                );
                let fleet = one_place(old_is_plain).await?;
                let database = &fleet.setup.app.database;
                sql(
                    database,
                    "UPDATE pool_execution_profiles SET placement='machines_first' WHERE pool_id='pool-gh'",
                )
                .await?;
                let (runner, placed) = fleet.running().await?;
                sql(
                    database,
                    "UPDATE runner_pools SET min_count=0,desired_count=0 WHERE id='pool-gh'",
                )
                .await?;
                if !old_is_plain {
                    cancel(database, 1000).await?;
                }
                let at = now_millis() - minutes * MINUTE;
                let gone = if left == "removed" {
                    format!("status='deleted',deleted_at={at}")
                } else {
                    "status='failed'".to_owned()
                };
                sql(
                    database,
                    &format!("UPDATE runners SET {gone},updated_at={at} WHERE id='{runner}'"),
                )
                .await?;
                if proven {
                    fleet.pass().await?;
                    fleet.cleaned(placed).await?;
                    fleet.pass().await?;
                    assert_eq!(unproven(database).await?, 0, "{what}: the control's setup");
                }
                let before = fleet.setup.github_registrations.accepted().len();
                if next_is_plain {
                    sql(
                        database,
                        &format!(
                            "{}{}",
                            run(200, "pull_request", "topic"),
                            job(2000, 200, 1, LABEL)
                        ),
                    )
                    .await?;
                } else {
                    another_run(database, 101, 1).await?;
                }
                // Out of reach, so only the built-in host could start it.
                let heard_ago = if minutes == 11 { 11 } else { 2 };
                for _ in 0..2 {
                    last_heard(database, HOST, heard_ago).await?;
                    pass(&fleet.setup).await?;
                }
                let started = fleet.setup.github_registrations.accepted().len() - before;
                if started != usize::from(proven) {
                    wrong.push(format!("{what}: {started} started on the built-in host"));
                }
                fleet.finish().await?;
            }
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    Ok(())
}

/// A full pool of warm machine runners gives up one of them for a waiting run,
/// and no second one while that place is on its way back. The run with the
/// first turn gets the place.
#[tokio::test]
async fn one_place_costs_one_warm_runner() -> Result<()> {
    let (fleet, runners) = warm_fleet(3, 3, 3).await?;
    let database = &fleet.setup.app.database;
    switch(database, true).await?;
    later(database, 5).await?;
    seen_listening(&fleet.setup).await?;
    another_run(database, 101, 6).await?;
    another_run(database, 100, 1).await?;
    for round in 1..=3 {
        fleet.pass().await?;
        let mut gone = 0;
        for runner in &runners {
            gone += i32::from(removed(database, runner).await?);
        }
        assert_eq!(gone, 1, "pass {round}: warm runners removed");
    }
    let mut evicted = None;
    for runner in &runners {
        if removed(database, runner).await? {
            evicted = Some(runner.clone());
        }
    }
    let evicted = evicted.context("the evicted runner")?;
    let placed: String =
        sqlx::query_scalar("SELECT id FROM workload_placements WHERE workload_id=?")
            .bind(&evicted)
            .fetch_one(database)
            .await?;
    fleet.cleaned(placed.parse()?).await?;
    fleet.pass().await?;
    fleet.pass().await?;
    assert_eq!(
        number(
            database,
            "SELECT COUNT(*) FROM runners r JOIN workload_placements p ON p.workload_id=r.id
              WHERE r.target_run_id=101 AND r.deleted_at IS NULL"
        )
        .await?,
        1,
        "the run with the first turn got no place"
    );
    fleet.finish().await
}

/// A request that waits for a machine is withdrawn when its pool has no room
/// left for a run, so that it no longer covers its job against other pools.
#[tokio::test]
async fn a_waiting_request_is_withdrawn_when_its_pool_has_no_room_left() -> Result<()> {
    let fleet = fleet(1).await?;
    let database = &fleet.setup.app.database;
    sql(database, "UPDATE host_resource_domains SET cpu_millis=0").await?;
    fleet.pass().await?;
    assert_eq!(requests(database).await?, 1, "the setup");
    sql(database, &pool("ci", 5, 99)).await?;
    switch(database, true).await?;
    sql(
        database,
        "UPDATE runner_pools SET max_count=1 WHERE id='pool-gh';
         INSERT INTO runners (id,pool_id,name,status,busy,created_at,updated_at)
           VALUES ('taken','pool-gh','taken','busy',1,unixepoch()*1000,unixepoch()*1000)",
    )
    .await?;
    for _ in 0..3 {
        fleet.pass().await?;
    }
    assert_eq!(
        (
            rows_in_service(database, "ci", Some(100)).await?,
            requests(database).await?
        ),
        (1, 0),
        "(the other pool's runners, the pool's requests)"
    );
    fleet.finish().await
}

/// What a machine finds on its return: its preparation fails, its start never
/// reached it, its start succeeded though the server gave it up, or its runner
/// is still connecting. The pool never records a start admission refuses, holds
/// no more than its one place and its machine no more than its budget, and once
/// the other pool's runner has the job one runner is left.
#[tokio::test]
async fn a_returned_machine_leaves_one_runner_per_job_and_every_place_is_accounted_for()
-> Result<()> {
    for found in [
        "its preparation fails",
        "its start never reached the machine",
        "it is still connecting",
        "its start succeeded late",
    ] {
        let fleet = one_place(false).await?;
        let database = &fleet.setup.app.database;
        let state = if found == "its preparation fails" {
            "preparing"
        } else {
            "connecting"
        };
        let (runner, placed) = bring(&fleet, state).await?;
        add_a_way_out(database).await?;
        if found == "its start succeeded late" {
            placement::set_state(database, placed, "starting", "uncertain").await?;
        }
        let accounted = async |when: String| -> Result<()> {
            assert!(
                unproven(database).await? <= 1,
                "{found}, {when}: the pool holds more than its one place"
            );
            assert_eq!(
                number(
                    database,
                    "SELECT COUNT(*) FROM workload_intents WHERE reason_code='pool_capacity_exhausted'"
                )
                .await?,
                0,
                "{found}, {when}: a start was recorded that admission refuses"
            );
            assert_eq!(
                number(
                    database,
                    "SELECT COUNT(*) FROM host_resource_domains d WHERE d.cpu_millis <
                       (SELECT COALESCE(SUM(a.cpu_millis),0) FROM capacity_allocations a
                         WHERE a.host_id=d.host_id AND a.domain_id=d.id AND a.state!='released')"
                )
                .await?,
                0,
                "{found}, {when}: a machine over its budget"
            );
            Ok(())
        };
        for round in 1..=3 {
            quiet_pass(&fleet, 11).await?;
            accounted(format!("silent, pass {round}")).await?;
        }
        assert_eq!(
            rows_in_service(database, "ci", Some(100)).await?,
            1,
            "{found}: the other pool serves the job"
        );

        // The machine returns.
        heard(database, HOST).await?;
        match found {
            "its preparation fails" => {
                fleet
                    .failed(placed, "prepare_environment", FailureCode::Dependency, None)
                    .await?;
            }
            "its start never reached the machine" => {
                fleet
                    .failed(placed, "start_runner", FailureCode::Dependency, None)
                    .await?;
            }
            "its start succeeded late" => fleet.started(placed).await?,
            _ => {}
        }
        for round in 1..=3 {
            heard(database, SECOND_HOST).await?;
            fleet.pass().await?;
            accounted(format!("back, pass {round}")).await?;
        }
        // GitHub gives the job to the other pool's runner.
        sql(
            database,
            "UPDATE workflow_jobs SET status='in_progress',started_at=unixepoch()*1000,updated_at=unixepoch()*1000,
               runner_name=(SELECT name FROM runners WHERE pool_id='ci' AND target_run_id=100 AND deleted_at IS NULL)
             WHERE id=1000",
        )
        .await?;
        later(database, PAST_GRACE).await?;
        for round in 1..=3 {
            heard(database, SECOND_HOST).await?;
            fleet.pass().await?;
            accounted(format!("job taken, pass {round}")).await?;
        }
        let late = number(
            database,
            &format!(
                "SELECT deleted_at IS NULL AND status!='failed' FROM runners WHERE id='{runner}'"
            ),
        )
        .await?;
        let all = number(
            database,
            "SELECT COUNT(*) FROM runners WHERE target_run_id=100 AND deleted_at IS NULL
               AND status IN ('starting','online','idle','busy')",
        )
        .await?;
        // A runner still connecting is never removed; every other is.
        let connecting = i64::from(found == "it is still connecting");
        assert_eq!(
            (late, all),
            (connecting, 1 + connecting),
            "{found}: (the late runner is in service, the job's runners in service)"
        );
        fleet.finish().await?;
    }
    Ok(())
}

/// A runner placed before its machine was recovered or enrolled again can't be
/// inspected any more, so it covers no run: the job gets another runner though
/// the machine's heartbeats are fresh, and the old row goes. A recovered machine
/// has no work authority until it has delivered its inventory; with it, the
/// pool may use the machine again if it has a place besides the old runner's.
#[tokio::test]
async fn a_runner_of_an_earlier_epoch_never_covers_its_run() -> Result<()> {
    for (delivered, first_max, first_pool) in
        [(false, 5, 0), (false, 1, 0), (true, 5, 1), (true, 1, 0)]
    {
        let what =
            format!("inventory delivered: {delivered}, the first pool's maximum {first_max}");
        let fleet = fleet(1).await?;
        let database = &fleet.setup.app.database;
        sql(
            database,
            &format!("UPDATE runner_pools SET max_count={first_max} WHERE id='pool-gh'"),
        )
        .await?;
        let (runner, _) = fleet.running().await?;
        sql(database, &pool("ci", 5, 99)).await?;
        switch(database, true).await?;
        recovered(database, delivered).await?;
        for _ in 0..2 {
            recovered_pass(&fleet, delivered).await?;
        }
        let old = number(
            database,
            &format!("SELECT COUNT(*) FROM runners WHERE id='{runner}' AND deleted_at IS NULL"),
        )
        .await?;
        assert_eq!(
            (
                rows_in_service(database, "pool-gh", Some(100)).await? - old,
                rows_in_service(database, "ci", Some(100)).await?
            ),
            (first_pool, 1 - first_pool),
            "{what}: new runners for the job (first pool, other pool)"
        );
        later(database, PAST_GRACE).await?;
        recovered_pass(&fleet, delivered).await?;
        assert!(
            removed(database, &runner).await?,
            "{what}: the runner's row stays"
        );
        fleet.finish().await?;
    }
    Ok(())
}

/// The first machine starts a new epoch, as a recovery does: its inventory and
/// work authority are gone until, with `delivered`, its agent has sent the new
/// inventory and probed its backends again.
async fn recovered(database: &SqlitePool, delivered: bool) -> Result<()> {
    sql(
        database,
        &format!(
            "UPDATE fleet_hosts SET epoch=epoch+1,authority_expires_at=NULL WHERE id='{HOST}'"
        ),
    )
    .await?;
    if delivered {
        let now = now_millis();
        sql(
            database,
            &format!(
                "UPDATE fleet_hosts SET inventory_complete=1,last_inventory_at={now},inventory_epoch=epoch,
                     inventory_session_id=agent_session_id,inventory_boot_id=boot_id WHERE id='{HOST}';
                 UPDATE host_backends SET probe_epoch=(SELECT epoch FROM fleet_hosts WHERE id='{HOST}')
                   WHERE host_id='{HOST}';"
            ),
        )
        .await?;
    }
    Ok(())
}

/// A pass while the recovered machine sends heartbeats, with work authority
/// only once its inventory is in.
async fn recovered_pass(fleet: &Fleet, delivered: bool) -> Result<()> {
    if delivered {
        return fleet.pass().await;
    }
    let database = &fleet.setup.app.database;
    sql(
        database,
        &format!(
            "UPDATE fleet_hosts SET last_heartbeat_at={},authority_expires_at=NULL WHERE id='{HOST}'",
            now_millis()
        ),
    )
    .await?;
    pass(&fleet.setup).await
}

/// Silence changes nothing for plain jobs: the pool with the warm runner still
/// owns its job and keeps the runner, and an unconfirmed plain runner does not
/// stop a plain start on the built-in host.
#[tokio::test]
async fn plain_jobs_and_pools_without_run_labels_ignore_silence() -> Result<()> {
    for on in [true, false] {
        let what = format!("setting on: {on}");
        let fleet = one_place(true).await?;
        let database = &fleet.setup.app.database;
        let (runner, _) = fleet.running().await?;
        add_a_way_out(database).await?;
        switch(database, on).await?;
        sql(
            database,
            &format!(
                "UPDATE runner_pools SET min_count=0 WHERE id='pool-gh';{}{}",
                run(200, "pull_request", "topic"),
                job(2000, 200, 1, LABEL)
            ),
        )
        .await?;
        later(database, 5).await?;
        for _ in 0..3 {
            quiet_pass(&fleet, 11).await?;
        }
        assert_eq!(
            (
                removed(database, &runner).await?,
                rows_in_service(database, "ci", None).await?,
                gridops_core::queued_job_ownership(database)
                    .await?
                    .into_iter()
                    .map(|owner| owner.pool_id)
                    .collect::<Vec<_>>()
            ),
            (false, 0, vec!["pool-gh".to_owned()]),
            "{what}: (the silent runner removed, the other pool's runners, the job's owner)"
        );
        fleet.finish().await?;

        let fleet = one_place(true).await?;
        let database = &fleet.setup.app.database;
        sql(
            database,
            "UPDATE pool_execution_profiles SET placement='machines_first' WHERE pool_id='pool-gh'",
        )
        .await?;
        switch(database, on).await?;
        let (_, placed) = fleet.registered().await?;
        placement::set_state(database, placed, "starting", "uncertain").await?;
        sql(
            database,
            &format!(
                "{}{}",
                run(200, "pull_request", "topic"),
                job(2000, 200, 1, LABEL)
            ),
        )
        .await?;
        for _ in 0..3 {
            last_heard(database, HOST, 11).await?;
            pass(&fleet.setup).await?;
        }
        assert_eq!(
            fleet.setup.manager.starts("docker"),
            ["pool-gh"],
            "{what}: the built-in host's plain start"
        );
        fleet.finish().await?;
    }
    Ok(())
}

/// Whatever state one of the pool's runners is in, the pool records a start for
/// a run exactly when admission's count of the pool would take it: none while
/// the runner is not proven gone, one once it is, and never one that admission
/// then refuses. The runner is either the only one of a pool of one, started for
/// a run, or a plain one of a pool of two with a warm runner beside it.
#[tokio::test]
async fn the_place_count_agrees_with_admission() -> Result<()> {
    let mut wrong = Vec::new();
    let per_run_states = [
        "preparing",
        "connecting",
        "idle",
        "busy",
        "uncertain",
        "row failed",
        "row removed",
        "earlier epoch",
        "proven gone",
    ];
    let plain_states = [
        "preparing",
        "connecting",
        "idle",
        "busy",
        "uncertain",
        "row failed",
        "row removed",
        "row long removed",
        "proven gone",
    ];
    let cases = per_run_states
        .into_iter()
        .map(|state| (false, state))
        .chain(plain_states.into_iter().map(|state| (true, state)));
    for (plain, state) in cases {
        let mut warm = Vec::new();
        let (fleet, runner, placed) = if plain {
            let (fleet, runners) = warm_fleet(1, 2, 1).await?;
            warm = runners;
            let database = &fleet.setup.app.database;
            switch(database, true).await?;
            sql(
                database,
                "UPDATE runner_pools SET min_count=2,desired_count=2 WHERE id='pool-gh'",
            )
            .await?;
            let (runner, placed) = bring(&fleet, state).await?;
            later(database, 5).await?;
            seen_listening(&fleet.setup).await?;
            (fleet, runner, placed)
        } else {
            let fleet = one_place(false).await?;
            let (runner, placed) = bring(&fleet, state).await?;
            (fleet, runner, placed)
        };
        let database = &fleet.setup.app.database;
        add_platform(database, false, 8000).await?;
        let change = match state {
            "busy" => Some("status='busy',busy=1"),
            "row failed" => Some("status='failed'"),
            "row removed" | "proven gone" => Some("status='deleted',deleted_at=unixepoch()*1000"),
            "row long removed" => Some(
                "status='deleted',deleted_at=unixepoch()*1000-660000,updated_at=unixepoch()*1000-660000",
            ),
            _ => None,
        };
        if let Some(change) = change {
            sql(
                database,
                &format!("UPDATE runners SET {change} WHERE id='{runner}'"),
            )
            .await?;
        }
        if state == "row long removed" {
            super::place_kept::asked_when_it_left(database).await?;
        }
        match state {
            "uncertain" => {
                placement::set_state(database, placed, "running", "uncertain").await?;
            }
            "earlier epoch" => {
                sql(
                    database,
                    &format!("UPDATE fleet_hosts SET epoch=epoch+1 WHERE id='{HOST}'"),
                )
                .await?;
            }
            "proven gone" => {
                // No plain replacement is asked for before the run arrives:
                // one queued first may rightly take the place.
                if plain {
                    sql(
                        database,
                        "UPDATE runner_pools SET min_count=1,desired_count=1 WHERE id='pool-gh'",
                    )
                    .await?;
                }
                fleet.pass().await?;
                fleet.cleaned(placed).await?;
            }
            _ => {}
        }
        let held = number(
            database,
            "SELECT COUNT(*) FROM runners WHERE target_run_id IS NOT NULL",
        )
        .await?;
        another_run(database, 101, 1).await?;
        for _ in 0..2 {
            heard(database, SECOND_HOST).await?;
            fleet.pass().await?;
        }
        let recorded = number(
            database,
            "SELECT COUNT(*) FROM runners WHERE target_run_id IS NOT NULL",
        )
        .await?
            - held;
        let refused = number(
            database,
            "SELECT COUNT(*) FROM workload_intents WHERE reason_code='pool_capacity_exhausted'",
        )
        .await?;
        if (recorded, refused) != (i64::from(state == "proven gone"), 0) {
            wrong.push(format!(
                "a plain holder: {plain}, {state}: {recorded} starts recorded for the run, {refused} starts refused by admission"
            ));
        }
        // Beside a holder whose place is not on its way back, a warm runner is
        // given up: what follows from that is part of the count above.
        if plain {
            if state == "idle" {
                warm.push(runner);
            }
            let mut gone = 0;
            for runner in &warm {
                gone += i32::from(removed(database, runner).await?);
            }
            let given_up = [
                "preparing",
                "connecting",
                "idle",
                "busy",
                "row long removed",
            ]
            .contains(&state);
            if gone != i32::from(given_up) {
                wrong.push(format!("{state}: {gone} warm runners given up"));
            }
        }
        fleet.finish().await?;
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    Ok(())
}
