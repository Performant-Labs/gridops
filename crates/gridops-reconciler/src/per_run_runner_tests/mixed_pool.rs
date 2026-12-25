//! A pool that runs work on fleet machines and on the built-in host (#432). A
//! warm runner on a machine can't leave at once, so a run for the built-in host
//! must not lose its turn there while the place comes back, nor the place to a
//! new warm runner. And the turns of a run and an older plain job in such a pool.
//!
//! Whole reconciler passes on the real database file. The Mac's waiting line is
//! the manager's (`vm_slots`): the first pool in it gets the next free slot, and
//! one that misses a whole pass leaves it.

use super::blocked_starts::{
    SECOND_HOST, add_platform, job_on, last_heard, number, removed, rows_in_service, warm_fleet,
};
use super::two_pools::{machines_take_requests, same_request_in};
use super::*;
use start_tests::MacLine;

/// How often the slot of the Mac goes round here before a run must have had its
/// turn: the other pool may be ahead of it once while its place comes back.
const TURNS: usize = 2;

/// Another pool, `mac-only`, whose plain macOS jobs would keep the Mac's one slot
/// busy for ever.
fn mac_only() -> String {
    let jobs = (0..9)
        .map(|index| job(9000 + index, 900, 30, "mac-only\",\"macos"))
        .collect::<String>();
    format!(
        "{} UPDATE runner_pools SET provider='tart',providers='[\"tart\"]',tart_image='base',image='base' WHERE id='mac-only';
         {}{jobs}",
        pool("mac-only", 1, 5).replace(LABEL, "mac-only"),
        run(900, "pull_request", "topic"),
    )
}

/// `pool-gh` with a warm plain runner on its machine as its minimum and its
/// maximum of `max`, able to run macOS on the built-in Mac.
pub(super) async fn mixed(max: i64) -> Result<(Fleet, String)> {
    let (fleet, mut runners) = mixed_with(1, max).await?;
    Ok((fleet, runners.swap_remove(0)))
}

/// [`mixed`] with `warm` warm runners.
async fn mixed_with(warm: i64, max: i64) -> Result<(Fleet, Vec<String>)> {
    let (fleet, runners) = warm_fleet(warm, max, usize::try_from(warm)?).await?;
    let database = &fleet.setup.app.database;
    switch(database, true).await?;
    sql(
        database,
        "UPDATE runner_pools SET providers='[\"docker\",\"tart\"]',tart_image='base' WHERE id='pool-gh';
         UPDATE pool_execution_profiles SET placement='machines_first' WHERE pool_id='pool-gh';",
    )
    .await?;
    later(database, PAST_GRACE).await?;
    fleet.setup.manager.tart_gate.add_permits(50);
    Ok((fleet, runners))
}

/// The machine does at once what it is asked: prepares, starts and cleans up. A
/// second machine does nothing.
async fn machine_works(fleet: &Fleet) -> Result<()> {
    let open: Vec<(String, String)> = sqlx::query_as(
        "SELECT c.placement_id,c.kind FROM host_commands c
           JOIN workload_placements p ON p.id=c.placement_id AND p.host_id=?
          WHERE c.state='pending' AND c.kind IN ('prepare_environment','start_runner','cleanup')
          ORDER BY c.cursor",
    )
    .bind(HOST)
    .fetch_all(&fleet.setup.app.database)
    .await?;
    for (placement, kind) in open {
        let placement = placement.parse()?;
        match kind.as_str() {
            "prepare_environment" => fleet.prepared(placement).await?,
            "start_runner" => fleet.started(placement).await?,
            _ => fleet.cleaned(placement).await?,
        }
    }
    Ok(())
}

/// One pass, three minutes after the last one. The machine has worked by the
/// next, and GitHub has shown its runners idle since they started.
pub(super) async fn round(fleet: &Fleet) -> Result<()> {
    fleet.pass().await?;
    fleet.setup.tart_start_ended().await?;
    machine_works(fleet).await?;
    later(&fleet.setup.app.database, 3).await?;
    seen_listening(&fleet.setup).await
}

/// The Mac's line; without one the test asked for no Mac.
fn line(setup: &Setup) -> std::sync::MutexGuard<'_, Option<MacLine>> {
    setup
        .manager
        .mac_line
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub(super) fn mac(setup: &Setup, free: usize) {
    *line(setup) = Some(MacLine::new(free));
}

/// Someone else's VM, or the job `mac-only` has running, ends: a slot comes free.
async fn a_slot_comes_free(setup: &Setup) -> Result<()> {
    sql(
        &setup.app.database,
        "UPDATE workflow_jobs SET status='completed',conclusion='success',completed_at=unixepoch()*1000,updated_at=unixepoch()*1000
          WHERE id=(SELECT MIN(id) FROM workflow_jobs WHERE run_id=900 AND status='queued')
            AND EXISTS (SELECT 1 FROM runners WHERE pool_id='mac-only' AND deleted_at IS NULL);
         UPDATE runners SET status='deleted',deleted_at=unixepoch()*1000 WHERE pool_id='mac-only' AND deleted_at IS NULL;",
    )
    .await?;
    if let Some(line) = line(setup).as_mut() {
        line.freed();
    }
    Ok(())
}

/// The architecture of the built-in host's Linux runners, and the other one.
fn architectures() -> (&'static str, &'static str) {
    if cfg!(target_arch = "aarch64") {
        ("arm64", "x64")
    } else {
        ("x64", "arm64")
    }
}

/// How many runners `pool-gh` ever had for any job.
pub(super) async fn plain_ever(database: &SqlitePool) -> Result<i64> {
    number(
        database,
        "SELECT COUNT(*) FROM runners WHERE pool_id='pool-gh' AND target_run_id IS NULL",
    )
    .await
}

// ---------------------------------------------------------------------------
// The turn of a run on the built-in host
// ---------------------------------------------------------------------------

/// Maximum 1, and the place has a warm runner on a machine; another pool wants
/// the Mac's one slot all the time. The run starts when it is the pool's turn, and
/// costs one warm runner. So it is with GitHub's word on that runner there from
/// the start or only later, with the pool's setting on and off, and whether its
/// minimum or a younger plain job would fill the place.
#[tokio::test]
async fn a_run_keeps_its_turn_on_the_mac_while_a_machines_warm_runner_leaves() -> Result<()> {
    let mut wrong = Vec::new();
    for (shown_idle, on, minimum) in [
        (true, true, 1),
        (true, false, 1),
        (false, true, 1),
        (true, true, 0),
    ] {
        let (fleet, warm) = mixed(1).await?;
        let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
        switch(database, on).await?;
        sql(
            database,
            &format!(
                "UPDATE runner_pools SET min_count={minimum},idle_timeout_minutes=100000000 WHERE id='pool-gh'; {}{}{}",
                mac_only(),
                run(100, "pull_request", "topic"),
                job_on(1000, 100, 20, "macos"),
            ),
        )
        .await?;
        if shown_idle {
            seen_listening(setup).await?;
        }
        mac(setup, 0);
        let (mut turns, mut younger) = (0, minimum > 0);
        for pass in 1..=16 {
            if !younger && removed(database, &warm).await? {
                younger = true;
                sql(
                    database,
                    &format!(
                        "{}{}",
                        run(200, "pull_request", "topic"),
                        job(2000, 200, 1, &format!("{LABEL}\",\"linux")),
                    ),
                )
                .await?;
            }
            // The Mac's slot goes round every third pass.
            if pass % 3 == 0 {
                a_slot_comes_free(setup).await?;
            }
            round(&fleet).await?;
            if rows_in_service(database, "pool-gh", Some(100)).await? > 0 {
                break;
            }
            turns = setup.manager.starts("tart").len();
        }
        let started = rows_in_service(database, "pool-gh", Some(100)).await?;
        let returned = line(setup)
            .as_ref()
            .map_or(0, |line| line.returned("pool-gh"));
        let plain = plain_ever(database).await?;
        if started != 1 || turns > TURNS || returned != 0 || plain != 1 {
            wrong.push(format!(
                "idle at GitHub from the start: {shown_idle}, setting on: {on}, minimum {minimum}: \
                 {started} runners for the run after {turns} turns of the other pool, \
                 {returned} admissions given back, {plain} warm runners of the pool"
            ));
        }
        fleet.finish().await?;
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    Ok(())
}

/// Until GitHub has shown the machine's runner idle for long enough no place can
/// come free, so the Mac is not asked to keep room for the run.
#[tokio::test]
async fn the_mac_is_not_asked_for_a_run_whose_place_cannot_come_free_yet() -> Result<()> {
    let (fleet, warm) = mixed(1).await?;
    let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
    sql(
        database,
        &format!(
            "{}{}",
            run(100, "pull_request", "topic"),
            job_on(1000, 100, 1, "macos")
        ),
    )
    .await?;
    mac(setup, 1);
    for _ in 0..2 {
        fleet.pass().await?;
    }
    assert!(!removed(database, &warm).await?, "the warm runner");
    assert_eq!(
        line(setup)
            .as_ref()
            .map_or(0, |line| line.returned("pool-gh")),
        0,
        "admissions given back"
    );
    fleet.finish().await
}

/// Both of the pool's places have a warm runner: one on the built-in host, and a
/// newer one on a machine, whose id this answers. And run 100 waits for the Mac.
async fn one_on_the_host_and_one_on_a_machine() -> Result<(Fleet, String)> {
    let (fleet, _) = warm_fleet(0, 2, 0).await?;
    let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
    switch(database, true).await?;
    sql(
        database,
        "UPDATE runner_pools SET min_count=1,desired_count=1,providers='[\"docker\",\"tart\"]',tart_image='base' WHERE id='pool-gh';
         UPDATE pool_execution_profiles SET placement='host_first' WHERE pool_id='pool-gh';",
    )
    .await?;
    setup.manager.tart_gate.add_permits(50);
    for _ in 0..2 {
        fleet.pass().await?;
    }
    assert_eq!(setup.manager.starts("docker").len(), 1, "the setup");
    later(database, 1).await?;
    sql(
        database,
        "UPDATE runner_pools SET min_count=2,desired_count=2 WHERE id='pool-gh';
         UPDATE pool_execution_profiles SET placement='machines' WHERE pool_id='pool-gh';",
    )
    .await?;
    let (on_machine, _) = fleet.running().await?;
    sql(
        database,
        "UPDATE pool_execution_profiles SET placement='host_first' WHERE pool_id='pool-gh'",
    )
    .await?;
    later(database, PAST_GRACE).await?;
    seen_listening(setup).await?;
    sql(
        database,
        &format!(
            "{}{}",
            run(100, "pull_request", "topic"),
            job_on(1000, 100, 1, "macos")
        ),
    )
    .await?;
    Ok((fleet, on_machine))
}

/// The Mac is full, so the run can't start. No warm runner goes before the Mac has
/// admitted it, since the one on the built-in host can go then.
#[tokio::test]
async fn a_warm_runner_of_the_built_in_host_stays_until_the_mac_admits_the_run() -> Result<()> {
    let (fleet, on_machine) = one_on_the_host_and_one_on_a_machine().await?;
    let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
    mac(setup, 0);
    for _ in 0..3 {
        round(&fleet).await?;
    }
    assert_eq!(in_line(setup), ["pool-gh"], "the Mac was asked");
    assert_eq!(
        (
            setup.manager.removed().len(),
            removed(database, &on_machine).await?,
            setup.app.kept_places.run("pool-gh"),
        ),
        (0, false, None),
        "(built-in runners gone, the machine's runner gone, the run that keeps a place)"
    );
    fleet.finish().await
}

/// The one on the built-in host is free at once, so it goes and the run starts in the
/// same pass.
#[tokio::test]
async fn a_warm_runner_of_the_built_in_host_goes_before_one_on_a_machine() -> Result<()> {
    let (fleet, on_machine) = one_on_the_host_and_one_on_a_machine().await?;
    let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
    fleet.pass().await?;
    setup.tart_start_ended().await?;
    assert_eq!(
        (
            setup.manager.removed().len(),
            removed(database, &on_machine).await?,
            rows_in_service(database, "pool-gh", Some(100)).await?,
        ),
        (1, false, 1),
        "(built-in runners gone, the machine's runner gone, runners for the run)"
    );
    fleet.finish().await
}

/// A full pool of one: Linux on both, with different architectures, and the warm runner
/// is on a machine of the one the built-in host has not. The built-in Docker host has no
/// room. Returns the architecture of that host too.
async fn warm_on_a_machine_unlike_the_host() -> Result<(Fleet, &'static str)> {
    let (fleet, _) = warm_fleet(0, 1, 0).await?;
    let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
    switch(database, true).await?;
    let (own, other) = architectures();
    sql(
        database,
        &format!(
            "UPDATE fleet_hosts SET architecture='{other}';
             UPDATE host_backends SET architecture='{other}',
               capabilities_json=json_set(capabilities_json,'$.architecture','{other}');
             UPDATE pool_execution_profiles SET architecture='{other}',placement='machines_first' WHERE pool_id='pool-gh';
             UPDATE runner_pools SET min_count=1,desired_count=1 WHERE id='pool-gh';"
        ),
    )
    .await?;
    setup.manager.refuse_docker.store(true, Ordering::SeqCst);
    for _ in 0..3 {
        round(&fleet).await?;
    }
    assert_eq!(
        number(
            database,
            "SELECT COUNT(*) FROM runners r JOIN workload_placements p ON p.workload_id=r.id
              WHERE r.pool_id='pool-gh' AND r.deleted_at IS NULL AND r.status IN ('online','idle')"
        )
        .await?,
        1,
        "the setup: one warm runner, on the machine"
    );
    Ok((fleet, own))
}

/// Linux on both, with different architectures: the warm runner is on a machine
/// of the one the built-in host has not. The built-in Docker host has no line, and
/// other pools leave it room in every third pass only. The run gets that room the
/// second time at the latest, and costs one warm runner.
#[tokio::test]
async fn a_run_gets_the_built_in_docker_hosts_room_though_its_pools_warm_runner_is_elsewhere()
-> Result<()> {
    let (fleet, own) = warm_on_a_machine_unlike_the_host().await?;
    let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
    sql(
        database,
        &format!(
            "{}{}",
            run(100, "pull_request", "topic"),
            job_on(1000, 100, 1, own)
        ),
    )
    .await?;
    let mut had_room = 0;
    for pass in 1..=9 {
        let room = pass % 3 == 0;
        setup.manager.refuse_docker.store(!room, Ordering::SeqCst);
        round(&fleet).await?;
        if rows_in_service(database, "pool-gh", Some(100)).await? > 0 {
            break;
        }
        had_room += usize::from(room);
    }
    let (started, plain) = (
        rows_in_service(database, "pool-gh", Some(100)).await?,
        plain_ever(database).await?,
    );
    assert!(
        started == 1 && plain == 1 && had_room < TURNS,
        "{started} runners for the run after the host had room {had_room} times, \
         {plain} warm runners of the pool"
    );
    fleet.finish().await
}

/// GitHub gave no answer about the pool's only warm runner until the limit, so it makes
/// way for nobody now. The built-in host is not asked for room that no start can use
/// (#453).
#[tokio::test]
async fn the_host_is_not_asked_while_the_only_warm_runner_is_an_unanswered_one() -> Result<()> {
    for (marked, asked) in [(false, true), (true, false)] {
        let (fleet, own) = warm_on_a_machine_unlike_the_host().await?;
        let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
        sql(
            database,
            &format!(
                "{}{}",
                run(100, "pull_request", "topic"),
                job_on(1000, 100, 1, own)
            ),
        )
        .await?;
        later(database, PAST_GRACE).await?;
        if marked {
            sql(
                database,
                "INSERT INTO runner_events (id,runner_id,pool_id,level,event,message,created_at)
                   SELECT 'marked',id,pool_id,'warning','runner.github_unanswered_limit','No answer',unixepoch()*1000
                     FROM runners WHERE pool_id='pool-gh' AND deleted_at IS NULL",
            )
            .await?;
        }
        let before = setup.manager.admissions("docker").len();
        fleet.pass().await?;
        assert_eq!(
            setup.manager.admissions("docker").len() > before,
            asked,
            "marked: {marked}; whether the host was asked"
        );
        fleet.finish().await?;
    }
    Ok(())
}

/// Two places, one busy. A macOS run waits in the Mac's line with the other one
/// free, until a younger run takes that one for Linux. Then the busy runner ends
/// and its place is on its way back. The pool keeps its turn in the line, ahead of
/// a pool that joined it later.
#[tokio::test]
async fn a_pool_stays_in_the_macs_line_while_one_of_its_places_comes_back() -> Result<()> {
    let (fleet, warm) = mixed(2).await?;
    let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
    let placement: String =
        sqlx::query_scalar("SELECT id FROM workload_placements WHERE workload_id=?")
            .bind(&warm)
            .fetch_one(database)
            .await?;
    sql(
        database,
        &format!(
            "UPDATE runners SET status='busy',busy=1 WHERE id='{warm}';
             UPDATE runner_pools SET min_count=0,desired_count=0 WHERE id='pool-gh'; {}{}",
            run(100, "pull_request", "topic"),
            job_on(1000, 100, 20, "macos")
        ),
    )
    .await?;
    mac(setup, 0);
    fleet.pass().await?;
    assert_eq!(
        line(setup).as_ref().map(MacLine::pools),
        Some(vec!["pool-gh".to_owned()]),
        "the setup: the pool waits in the Mac's line"
    );
    sql(
        database,
        &format!(
            "{}{}{}",
            mac_only(),
            run(200, "pull_request", "topic"),
            job_on(2000, 200, 5, "linux")
        ),
    )
    .await?;
    fleet.pass().await?;
    // The busy runner's job is done, and its machine has yet to prove it gone.
    sql(
        database,
        &format!(
            "UPDATE runners SET status='deleted',busy=0,deleted_at=unixepoch()*1000,updated_at=unixepoch()*1000 WHERE id='{warm}'"
        ),
    )
    .await?;
    for _ in 0..3 {
        fleet.pass().await?;
    }
    let line_then = line(setup).as_ref().map(MacLine::pools);
    fleet.cleaned(placement.parse()?).await?;
    fleet.pass().await?;
    a_slot_comes_free(setup).await?;
    for _ in 0..2 {
        fleet.pass().await?;
        setup.tart_start_ended().await?;
    }
    assert_eq!(
        setup.manager.starts("tart").first().map(String::as_str),
        Some("pool-gh"),
        "who got the Mac's next slot; the line while the place came back: {line_then:?}"
    );
    fleet.finish().await
}

// ---------------------------------------------------------------------------
// An older plain job and a younger run
// ---------------------------------------------------------------------------

/// `pool-gh` with two places, one busy and one with a warm macOS runner of the
/// built-in Mac, and Linux jobs placed as `placement` says.
async fn warm_on_the_mac(placement: &str) -> Result<Fleet> {
    let (fleet, _) = warm_fleet(0, 2, 0).await?;
    let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
    switch(database, true).await?;
    // The warm runner comes from a plain macOS job that is gone since.
    sql(
        database,
        &format!(
            "UPDATE runner_pools SET providers='[\"docker\",\"tart\"]',tart_image='base' WHERE id='pool-gh';
             UPDATE pool_execution_profiles SET placement='{placement}',enabled=0 WHERE pool_id='pool-gh';
             {}{}",
            run(300, "pull_request", "topic"),
            job(3000, 300, 1, &format!("{LABEL}\",\"macos")),
        ),
    )
    .await?;
    setup.manager.tart_gate.add_permits(50);
    fleet.pass().await?;
    setup.tart_start_ended().await?;
    fleet.pass().await?;
    cancel(database, 3000).await?;
    assert_eq!(setup.manager.starts("tart").len(), 1, "the setup");
    later(database, PAST_GRACE).await?;
    sql(
        database,
        "UPDATE pool_execution_profiles SET enabled=1 WHERE pool_id='pool-gh';
             UPDATE runner_pools SET min_count=2,desired_count=2 WHERE id='pool-gh';
             INSERT INTO runners (id,pool_id,name,status,busy,target_run_id,created_at,updated_at)
               VALUES ('at-work','pool-gh','at-work','busy',1,50,unixepoch()*1000,unixepoch()*1000);",
    )
    .await?;
    Ok(fleet)
}

/// The built-in host starts no Linux runners any more; the Mac still does macOS.
pub(super) async fn linux_off_the_built_in_host(database: &SqlitePool) -> Result<()> {
    sql(
        database,
        "UPDATE settings SET value='false' WHERE key='builtinRunnerHostEnabled'",
    )
    .await?;
    assert!(
        !gridops_core::builtin_host::is_enabled(database).await,
        "the setup: the built-in host is off"
    );
    Ok(())
}

/// A plain Linux job for `older` that has waited for eight minutes, and a run for
/// `younger` that has for one.
async fn an_older_job_and_a_younger_run(
    database: &SqlitePool,
    older: &str,
    younger: &str,
) -> Result<()> {
    sql(
        database,
        &format!(
            "{}{}{}{}",
            run(200, "pull_request", "topic"),
            job(2000, 200, 8, &format!("{LABEL}\",\"linux\",\"{older}")),
            run(100, "pull_request", "topic"),
            job_on(1000, 100, 1, younger),
        ),
    )
    .await
}

/// Three passes, then: plain runners on a machine, runners for run 100, warm
/// runners gone.
async fn served(fleet: &Fleet) -> Result<(i64, i64, usize)> {
    let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
    for _ in 0..3 {
        fleet.pass().await?;
        setup.tart_start_ended().await?;
    }
    Ok((
        number(
            database,
            "SELECT COUNT(*) FROM runners r JOIN workload_placements p ON p.workload_id=r.id
              WHERE r.pool_id='pool-gh' AND r.target_run_id IS NULL AND r.deleted_at IS NULL",
        )
        .await?,
        rows_in_service(database, "pool-gh", Some(100)).await?,
        setup.manager.removed().len(),
    ))
}

/// The warm runner fills the pool's desired count of 1, but has the wrong
/// architecture for the older job. The job counts as waiting all the same and gets
/// the place, not the run.
#[tokio::test]
async fn an_older_plain_job_that_no_warm_runner_can_take_is_served_before_a_run() -> Result<()> {
    let (fleet, _) = warm_fleet(0, 2, 0).await?;
    let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
    switch(database, true).await?;
    add_platform(database, false, 8000).await?;
    let (_, other) = architectures();
    // The warm runner is the built-in Docker host's.
    sql(
        database,
        "UPDATE runner_pools SET providers='[\"docker\",\"tart\"]',tart_image='base',min_count=1,desired_count=1 WHERE id='pool-gh';
         UPDATE pool_execution_profiles SET placement='machines_first',enabled=0 WHERE pool_id='pool-gh';",
    )
    .await?;
    setup.manager.tart_gate.add_permits(50);
    for _ in 0..2 {
        fleet.pass().await?;
    }
    assert_eq!(setup.manager.starts("docker").len(), 1, "the setup");
    later(database, PAST_GRACE).await?;
    sql(
        database,
        "UPDATE pool_execution_profiles SET enabled=1 WHERE pool_id='pool-gh';
         INSERT INTO runners (id,pool_id,name,status,busy,target_run_id,created_at,updated_at)
           VALUES ('at-work','pool-gh','at-work','busy',1,50,unixepoch()*1000,unixepoch()*1000);",
    )
    .await?;
    an_older_job_and_a_younger_run(database, other, "macos").await?;
    assert_eq!(
        served(&fleet).await?,
        (1, 0, 1),
        "(plain runners on the machine, runners for the run, warm runners gone)"
    );
    fleet.finish().await
}

/// A second run, younger than the job too, has asked for a machine that is full.
/// That holds back plain jobs younger than it, not the older one. A start for a full
/// machine waits there only while the built-in host is off for Linux.
#[tokio::test]
async fn the_waiting_request_of_a_younger_run_holds_no_older_plain_job_back() -> Result<()> {
    let fleet = warm_on_the_mac("machines_first").await?;
    let database = &fleet.setup.app.database;
    add_platform(database, false, 0).await?;
    linux_off_the_built_in_host(database).await?;
    sql(
        database,
        &format!(
            "UPDATE pool_execution_profiles SET placement='machines_first' WHERE pool_id='pool-gh';
             UPDATE runner_pools SET max_count=3 WHERE id='pool-gh'; {}{}",
            run(400, "pull_request", "topic"),
            job_on(4000, 400, 2, "arm64")
        ),
    )
    .await?;
    sql(
        database,
        "UPDATE runner_pools SET min_count=1,desired_count=1 WHERE id='pool-gh'",
    )
    .await?;
    fleet.pass().await?;
    assert_eq!(
        number(
            database,
            "SELECT COUNT(*) FROM workload_intents i JOIN runners r ON r.id=i.workload_id
              WHERE i.status='queued' AND r.target_run_id=400"
        )
        .await?,
        1,
        "the setup: the second run's request waits for the full machine"
    );
    sql(
        database,
        "UPDATE runner_pools SET max_count=2,min_count=2,desired_count=2 WHERE id='pool-gh'",
    )
    .await?;
    an_older_job_and_a_younger_run(database, "x64", "macos").await?;
    assert_eq!(
        served(&fleet).await?,
        (1, 0, 1),
        "(plain runners on the machine, runners for the run, warm runners gone)"
    );
    fleet.finish().await
}

/// The order on the other routes to a machine: platforms that run on machines only,
/// where the run is for a machine too, and the built-in host switched off for Linux.
/// The older job goes first.
#[tokio::test]
async fn an_older_plain_job_goes_first_on_every_route_to_a_machine() -> Result<()> {
    let mut wrong = Vec::new();
    for (placement, host_off, younger) in [
        ("machines", false, "arm64"),
        ("machines_first", true, "macos"),
        ("host_first", true, "macos"),
    ] {
        let fleet = warm_on_the_mac(placement).await?;
        let database = &fleet.setup.app.database;
        if host_off {
            linux_off_the_built_in_host(database).await?;
        } else {
            add_platform(database, false, 8000).await?;
        }
        an_older_job_and_a_younger_run(database, "x64", younger).await?;
        let served = served(&fleet).await?;
        if served != (1, 0, 1) {
            wrong.push(format!(
                "{placement}, built-in host off: {host_off}: (plain runners on the machine, runners for the run, warm runners gone) is {served:?}"
            ));
        }
        fleet.finish().await?;
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    Ok(())
}

/// Where nothing can take the older job now, because its machine is full or out of
/// reach and the built-in Docker host is full too, the warm runner makes way for the
/// run instead.
#[tokio::test]
async fn an_older_plain_job_no_machine_can_take_leaves_the_place_to_the_run() -> Result<()> {
    let mut wrong = Vec::new();
    for placement in ["machines_first", "host_first"] {
        for full in [true, false] {
            let fleet = warm_on_the_mac(placement).await?;
            let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
            setup.manager.refuse_docker.store(true, Ordering::SeqCst);
            if full {
                sql(
                    database,
                    &format!(
                        "UPDATE host_resource_domains SET cpu_millis=0 WHERE host_id='{HOST}'"
                    ),
                )
                .await?;
            }
            an_older_job_and_a_younger_run(database, "x64", "macos").await?;
            for _ in 0..3 {
                last_heard(database, HOST, if full { 0 } else { 20 }).await?;
                pass(setup).await?;
                setup.tart_start_ended().await?;
            }
            let served = (
                rows_in_service(database, "pool-gh", Some(100)).await?,
                setup.manager.removed().len(),
            );
            if served != (1, 1) {
                wrong.push(format!(
                    "{placement}, the machine is full: {full}, else out of reach: (runners for the run, warm runners gone) is {served:?}"
                ));
            }
            fleet.finish().await?;
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    Ok(())
}

/// Both places have a warm runner on a machine, and neither can leave at once. A
/// run costs one of them, and no second one while that place comes back. An older
/// job that needs another machine costs one as well in its pass.
#[tokio::test]
async fn no_second_warm_runner_goes_while_the_place_of_the_first_comes_back() -> Result<()> {
    for older_job in [false, true] {
        let (fleet, runners) = warm_fleet(2, 2, 2).await?;
        let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
        switch(database, true).await?;
        add_platform(database, false, 8000).await?;
        sql(
            database,
            "UPDATE runner_pools SET providers='[\"docker\",\"tart\"]',tart_image='base' WHERE id='pool-gh';
             UPDATE pool_execution_profiles SET placement='machines_first' WHERE pool_id='pool-gh';",
        )
        .await?;
        setup.manager.tart_gate.add_permits(50);
        later(database, PAST_GRACE).await?;
        seen_listening(setup).await?;
        if older_job {
            an_older_job_and_a_younger_run(database, "arm64", "macos").await?;
        } else {
            sql(
                database,
                &format!(
                    "{}{}",
                    run(100, "pull_request", "topic"),
                    job_on(1000, 100, 1, "macos")
                ),
            )
            .await?;
        }
        // The older job has the first place after one pass; the run is next.
        for pass in 1..=if older_job { 1 } else { 4 } {
            fleet.pass().await?;
            setup.tart_start_ended().await?;
            let mut gone = 0;
            for runner in &runners {
                gone += usize::from(removed(database, runner).await?);
            }
            assert_eq!(
                gone, 1,
                "with an older job: {older_job}, pass {pass}: warm runners gone"
            );
        }
        fleet.finish().await?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// What the kept place and the kept turn must not cost others
// ---------------------------------------------------------------------------

/// A pool of the Mac alone, with `jobs` waiting plain jobs. It comes before or after
/// `pool-gh` in a pass. The older pool is first, and [`mixed`] has made `pool-gh`
/// [`PAST_GRACE`] older than it was.
fn mac_pool(id: &str, before: bool, run_id: i64, jobs: i64) -> String {
    let created = if before { -10 * PAST_GRACE * MINUTE } else { 5 };
    let jobs = (0..jobs)
        .map(|index| job(run_id * 10 + index, run_id, 30, &format!("{id}\",\"macos")))
        .collect::<String>();
    format!(
        "{} UPDATE runner_pools SET provider='tart',providers='[\"tart\"]',tart_image='base',image='base' WHERE id='{id}';
         {}{jobs}",
        pool(id, 5, created).replace(LABEL, id),
        run(run_id, "pull_request", "topic"),
    )
}

fn in_line(setup: &Setup) -> Vec<String> {
    line(setup).as_ref().map(MacLine::pools).unwrap_or_default()
}

fn a_slot_is_free(setup: &Setup) {
    if let Some(line) = line(setup).as_mut() {
        line.freed();
    }
}

/// One pass over all pools, and the Mac's start it made has ended.
async fn whole_pass(setup: &Setup, fleet: Option<&Fleet>) -> Result<()> {
    match fleet {
        Some(fleet) => fleet.pass().await?,
        None => pass(setup).await?,
    }
    setup.tart_start_ended().await
}

/// How many passes it takes until each of three slots that come free is used.
async fn passes_per_slot(setup: &Setup, fleet: Option<&Fleet>) -> Result<Vec<usize>> {
    let mut needed = Vec::new();
    for slot in 1..=3 {
        a_slot_is_free(setup);
        let mut passes = 0;
        while setup.manager.starts("tart").len() < slot && passes < 6 {
            whole_pass(setup, fleet).await?;
            passes += 1;
        }
        needed.push(passes);
        for _ in 0..2 {
            whole_pass(setup, fleet).await?;
        }
    }
    Ok(needed)
}

/// The pool's one place is a busy runner's, which may work for hours, and a macOS
/// run waits. The pool has no use for a slot of the Mac, so another pool gets each
/// one in the pass it comes free. So it is in a pool of the Mac alone too.
#[tokio::test]
async fn a_busy_pool_delays_no_slot_of_the_mac() -> Result<()> {
    let (fleet, warm) = mixed(1).await?;
    let (mixed_setup, database) = (&fleet.setup, &fleet.setup.app.database);
    let waiting = format!(
        "{}{}",
        run(100, "pull_request", "topic"),
        job_on(1000, 100, 20, "macos")
    );
    sql(
        database,
        &format!(
            "UPDATE runners SET status='busy',busy=1 WHERE id='{warm}';
             UPDATE runner_pools SET min_count=0,desired_count=0 WHERE id='pool-gh'; {waiting}"
        ),
    )
    .await?;
    let alone = setup(&format!(
        "{} UPDATE runner_pools SET provider='tart',providers='[\"tart\"]',tart_image='base',image='base' WHERE id='mac-a';
         INSERT INTO runners (id,pool_id,name,status,busy,target_run_id,created_at,updated_at)
           VALUES ('at-work','mac-a','at-work','busy',1,50,unixepoch()*1000,unixepoch()*1000);
         {waiting}",
        pool("mac-a", 1, 1)
    ))
    .await?;
    switch(&alone.app.database, true).await?;
    alone.manager.tart_gate.add_permits(50);
    for (what, setup, fleet) in [
        ("machines and the Mac", mixed_setup, Some(&fleet)),
        ("the Mac alone", &alone, None),
    ] {
        mac(setup, 0);
        whole_pass(setup, fleet).await?;
        sql(&setup.app.database, &mac_pool("mac-b", false, 901, 9)).await?;
        for _ in 0..2 {
            whole_pass(setup, fleet).await?;
        }
        assert_eq!(passes_per_slot(setup, fleet).await?, [1, 1, 1], "{what}");
    }
    alone.finish().await?;
    fleet.finish().await
}

/// The line is `mac-first`, `pool-gh`, `mac-third`, and `pool-gh`'s place is still
/// to come back. The slot that comes free is `mac-first`'s, or nobody's because the
/// Mac's budget is full. `pool-gh` stays ahead of `mac-third`, wherever it comes in
/// the pass.
#[tokio::test]
async fn a_slot_for_the_pool_ahead_costs_no_turn() -> Result<()> {
    let mut wrong = Vec::new();
    for (first_before, third_before, budget_full) in [
        (true, false, false),
        (true, true, false),
        (false, true, false),
        (false, false, false),
        (true, true, true),
        (false, false, true),
    ] {
        let (fleet, warm) = mixed(1).await?;
        let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
        mac(setup, 0);
        sql(database, &mac_pool("mac-first", first_before, 901, 1)).await?;
        fleet.pass().await?;
        sql(
            database,
            &format!(
                "UPDATE runners SET status='deleted',deleted_at=unixepoch()*1000,updated_at=unixepoch()*1000 WHERE id='{warm}';
                 UPDATE runner_pools SET min_count=0,desired_count=0 WHERE id='pool-gh'; {}{}",
                run(100, "pull_request", "topic"),
                job_on(1000, 100, 20, "macos")
            ),
        )
        .await?;
        fleet.pass().await?;
        sql(database, &mac_pool("mac-third", third_before, 902, 3)).await?;
        fleet.pass().await?;
        let what = format!(
            "before pool-gh in a pass: mac-first {first_before}, mac-third {third_before}; budget full: {budget_full}"
        );
        assert_eq!(
            in_line(setup),
            ["mac-first", "pool-gh", "mac-third"],
            "the setup: {what}"
        );
        if let Some(line) = line(setup).as_mut() {
            line.freed();
            line.budget_full = budget_full;
        }
        for _ in 0..3 {
            whole_pass(setup, Some(&fleet)).await?;
        }
        let after = in_line(setup);
        let at = |pool: &str| after.iter().position(|waits| waits == pool);
        if at("pool-gh").is_none() || at("pool-gh") > at("mac-third") {
            wrong.push(format!("{what}: {after:?}"));
        }
        fleet.finish().await?;
    }
    assert!(
        wrong.is_empty(),
        "the line afterwards\n{}",
        wrong.join("\n")
    );
    Ok(())
}

/// `mac-first` is ahead of `pool-gh` in the line and in every pass. Its start still
/// runs when `pool-gh`, whose place is to come back, would ask to keep its turn, and
/// the manager answers nobody then. That pass costs `pool-gh` no turn: it is ahead of
/// `mac-first`'s next job.
#[tokio::test]
async fn another_pools_running_start_costs_no_turn() -> Result<()> {
    let (fleet, warm) = mixed(1).await?;
    let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
    mac(setup, 0);
    sql(database, &mac_pool("mac-first", true, 901, 1)).await?;
    fleet.pass().await?;
    sql(
        database,
        &format!(
            "UPDATE runners SET status='deleted',deleted_at=unixepoch()*1000,updated_at=unixepoch()*1000 WHERE id='{warm}';
             UPDATE runner_pools SET min_count=0,desired_count=0 WHERE id='pool-gh'; {}{}",
            run(100, "pull_request", "topic"),
            job_on(1000, 100, 20, "macos")
        ),
    )
    .await?;
    fleet.pass().await?;
    assert_eq!(in_line(setup), ["mac-first", "pool-gh"], "the setup");
    let permits = setup.manager.tart_gate.forget_permits(50);
    a_slot_is_free(setup);
    fleet.pass().await?;
    assert!(setup.app.tart.claimed(), "the setup: the start still runs");
    assert_eq!(in_line(setup), ["pool-gh"], "the setup: it has the slot");
    setup.manager.tart_gate.add_permits(permits);
    setup.tart_start_ended().await?;
    sql(database, &job(9100, 901, 30, "mac-first\",\"macos")).await?;
    fleet.pass().await?;
    assert_eq!(in_line(setup), ["pool-gh", "mac-first"]);
    fleet.finish().await
}

/// The built-in Docker host refuses every start, for its disk is full. The run for
/// it costs no warm runner, and a job for the machine is served.
#[tokio::test]
async fn a_host_that_refuses_every_start_takes_no_place_from_the_machines() -> Result<()> {
    let (fleet, _) = warm_fleet(0, 1, 0).await?;
    let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
    switch(database, true).await?;
    let (own, other) = architectures();
    sql(
        database,
        &format!(
            "UPDATE fleet_hosts SET architecture='{other}';
             UPDATE host_backends SET architecture='{other}',capabilities_json=json_set(capabilities_json,'$.architecture','{other}');
             UPDATE pool_execution_profiles SET architecture='{other}',placement='machines_first' WHERE pool_id='pool-gh';
             UPDATE runner_pools SET min_count=1,desired_count=1 WHERE id='pool-gh';"
        ),
    )
    .await?;
    setup.manager.refuse_docker.store(true, Ordering::SeqCst);
    for _ in 0..3 {
        round(&fleet).await?;
    }
    assert_eq!(plain_ever(database).await?, 1, "the setup: a warm runner");
    sql(
        database,
        &format!(
            "{}{}",
            run(100, "pull_request", "topic"),
            job_on(1000, 100, 1, own)
        ),
    )
    .await?;
    for _ in 0..8 {
        round(&fleet).await?;
    }
    assert_eq!(rows_in_service(database, "pool-gh", None).await?, 1);
    assert_eq!(plain_ever(database).await?, 1, "the same runner as before");
    fleet.finish().await
}

/// The Mac admits the run's start, and then loses it. The place stays the run's, so
/// the next try costs no second warm runner.
#[tokio::test]
async fn a_start_on_the_mac_that_fails_costs_no_second_warm_runner() -> Result<()> {
    let (fleet, _) = mixed(1).await?;
    let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
    sql(
        database,
        &format!(
            "UPDATE runner_pools SET idle_timeout_minutes=100000000 WHERE id='pool-gh'; {}{}",
            run(100, "pull_request", "topic"),
            job_on(1000, 100, 1, "macos")
        ),
    )
    .await?;
    seen_listening(setup).await?;
    mac(setup, 1);
    setup.manager.tart_start_drops.store(true, Ordering::SeqCst);
    let mut trace = Vec::new();
    for pass in 1..=14 {
        if setup.manager.starts("tart").len() == 1 {
            setup
                .manager
                .tart_start_drops
                .store(false, Ordering::SeqCst);
        }
        if pass == 9 {
            a_slot_is_free(setup);
        }
        round(&fleet).await?;
        trace.push((
            setup.manager.starts("tart").len(),
            plain_ever(database).await?,
            rows_in_service(database, "pool-gh", Some(100)).await?,
        ));
    }
    assert!(
        trace.iter().any(|(starts, _, _)| *starts == 2)
            && trace.iter().all(|(_, plain, _)| *plain == 1),
        "pass by pass (starts on the Mac, plain runners so far, runners for the run): {trace:?}"
    );
    fleet.finish().await
}

/// The Mac stays full, with VMs of other software. A place kept for the run serves
/// the pool's other jobs again after half an hour, and no second warm runner goes
/// before the Mac has admitted a run.
#[tokio::test]
async fn a_place_is_kept_for_half_an_hour_at_most() -> Result<()> {
    let (fleet, _) = mixed(1).await?;
    let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
    sql(
        database,
        &format!(
            "UPDATE runner_pools SET idle_timeout_minutes=100000000 WHERE id='pool-gh'; {}{}",
            run(100, "pull_request", "topic"),
            job_on(1000, 100, 1, "macos")
        ),
    )
    .await?;
    seen_listening(setup).await?;
    mac(setup, 0);
    for _ in 0..6 {
        round(&fleet).await?;
    }
    assert_eq!(
        rows_in_service(database, "pool-gh", None).await?,
        0,
        "the setup: the warm runner made way, and the run keeps the place"
    );
    setup.app.kept_places.age(31);
    for _ in 0..8 {
        round(&fleet).await?;
    }
    assert_eq!(
        (
            rows_in_service(database, "pool-gh", None).await?,
            plain_ever(database).await?
        ),
        (1, 2),
        "a warm runner again, and it stays"
    );
    a_slot_is_free(setup);
    for _ in 0..8 {
        round(&fleet).await?;
        if rows_in_service(database, "pool-gh", Some(100)).await? == 0 && in_line(setup).is_empty()
        {
            a_slot_is_free(setup);
        }
    }
    assert_eq!(
        rows_in_service(database, "pool-gh", Some(100)).await?,
        1,
        "the run starts once the Mac admits it"
    );
    fleet.finish().await
}

/// An older plain macOS job is ahead of the run. The place a warm runner leaves is
/// that job's, so it is kept for no run.
#[tokio::test]
async fn no_place_is_kept_for_a_run_behind_an_older_job() -> Result<()> {
    let (fleet, _) = mixed(1).await?;
    let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
    an_older_job_and_a_younger_run(database, "x64", "macos").await?;
    sql(
        database,
        &format!("UPDATE workflow_jobs SET labels='[\"{LABEL}\",\"macos\"]' WHERE id=2000"),
    )
    .await?;
    seen_listening(setup).await?;
    mac(setup, 1);
    for pass in 1..=3 {
        fleet.pass().await?;
        assert_eq!(setup.app.kept_places.run("pool-gh"), None, "pass {pass}");
        setup.tart_start_ended().await?;
    }
    fleet.finish().await
}

/// The job of the plain runner at `at` of those a pool wants.
fn without_a_runner(at: usize) -> gridops_core::JobWithoutRunner {
    gridops_core::JobWithoutRunner {
        at,
        repository_id: 1,
        labels: Vec::new(),
    }
}

/// While a run waits every plain job without a runner is listed at its turn, whatever
/// the desired count lacks, so that one that can't start hides none behind it. The
/// starts for the desired count come last. Without a run there are none besides.
#[test]
fn every_plain_job_without_a_runner_is_listed_while_a_run_waits() {
    use gridops_core::{PoolDemand, RunTarget, RunnerPurpose};
    let run = RunnerPurpose::Run(RunTarget {
        run_id: 100,
        label: "label--run-100".to_owned(),
        repository_id: 1,
        labels: Vec::new(),
    });
    let plain = RunnerPurpose::Plain;
    let demand = |wanted: &[&RunnerPurpose]| PoolDemand {
        wanted: wanted.iter().map(|purpose| (*purpose).clone()).collect(),
        without_a_runner: (0..wanted.len())
            .filter(|at| *wanted[*at] == plain)
            .map(without_a_runner)
            .collect(),
        ..PoolDemand::default()
    };
    let turns = |demand: &PoolDemand, missing| {
        let starts = crate::per_run::starts(demand, missing, true);
        starts.into_iter().map(|(turn, _)| turn).collect::<Vec<_>>()
    };
    let jobs = demand(&[&plain, &plain, &run, &plain]);
    assert_eq!(turns(&jobs, 0), [0, 1, 2, 3]);
    assert_eq!(turns(&jobs, 2), [0, 1, 2, 3, 4, 4]);
    let no_run = demand(&[&plain, &plain]);
    assert!(turns(&no_run, 0).is_empty());
    assert_eq!(turns(&no_run, 1), [0]);
}

/// A start that can't be made ends those that ask for the same: a job of another
/// repository or with other labels, a run and the desired count go on.
#[test]
fn a_start_that_cant_be_made_ends_only_those_with_the_same_need() {
    use gridops_core::{JobWithoutRunner, PoolDemand, RunTarget, RunnerPurpose};
    let run = RunnerPurpose::Run(RunTarget {
        run_id: 100,
        label: "label--run-100".to_owned(),
        repository_id: 1,
        labels: Vec::new(),
    });
    let plain = RunnerPurpose::Plain;
    let job = |at, repository_id, label: &str| JobWithoutRunner {
        at,
        repository_id,
        labels: vec![label.to_owned()],
    };
    let demand = PoolDemand {
        wanted: vec![
            plain.clone(),
            plain.clone(),
            plain.clone(),
            plain.clone(),
            run.clone(),
        ],
        without_a_runner: vec![
            job(0, 1, "macos"),
            job(1, 1, "macos"),
            job(2, 2, "macos"),
            job(3, 1, "linux"),
        ],
        ..PoolDemand::default()
    };
    let mut starting =
        crate::per_run::Starting::new(&demand, crate::early_pass::PassKind::Normal, true, 1, 1);
    let ended = |starting: &mut crate::per_run::Starting<'_>| {
        [&plain, &plain, &plain, &plain, &run, &plain]
            .into_iter()
            .enumerate()
            .map(|(at, purpose)| {
                starting.at = at;
                starting.ended(purpose)
            })
            .collect::<Vec<_>>()
    };
    starting.end(&plain);
    assert_eq!(
        ended(&mut starting),
        [true, true, false, false, false, false],
        "the first job"
    );
    starting.at = 5;
    starting.end(&plain);
    assert_eq!(
        ended(&mut starting),
        [true, true, false, false, false, true],
        "and the desired count"
    );
}
/// The desired count holds two runners for each job. The one job that got none leaves
/// neither of its two to a runner of another kind (#453).
#[test]
fn a_job_without_a_runner_leaves_none_of_its_share_to_another_kind() {
    use gridops_core::{PoolDemand, RunTarget, RunnerPurpose};
    let run = RunnerPurpose::Run(RunTarget {
        run_id: 100,
        label: "label--run-100".to_owned(),
        repository_id: 1,
        labels: Vec::new(),
    });
    let demand = PoolDemand {
        wanted: vec![RunnerPurpose::Plain, run],
        without_a_runner: vec![without_a_runner(0)],
        ..PoolDemand::default()
    };
    for (missing, share, all) in [(2, 1, false), (2, 2, true), (3, 2, false)] {
        let mut starting = crate::per_run::Starting::new(
            &demand,
            crate::early_pass::PassKind::Normal,
            true,
            missing,
            0,
        );
        starting.for_each_job = share;
        starting.at = 2;
        assert_eq!(
            starting.has_all_its_plain_runners(),
            all,
            "{missing} missing, {share} for each job"
        );
    }
}

/// Of the plain runners wanted ahead of a run only those that are the first of their
/// job are listed there. A further one is among those for the desired count, which come
/// last. In a pool that runs on machines only the list is as it was before #432.
#[test]
fn a_jobs_further_runners_come_after_the_runs() {
    use gridops_core::{PoolDemand, RunTarget, RunnerPurpose};
    let run = RunnerPurpose::Run(RunTarget {
        run_id: 100,
        label: "label--run-100".to_owned(),
        repository_id: 1,
        labels: Vec::new(),
    });
    let plain = RunnerPurpose::Plain;
    // A further runner of a job that has one, a job that has none, and the run.
    let demand = PoolDemand {
        wanted: vec![plain.clone(), plain.clone(), run.clone()],
        without_a_runner: vec![without_a_runner(1)],
        spare_plain: vec!["warm".to_owned()],
        ..PoolDemand::default()
    };
    let starts = |missing, mixed| crate::per_run::starts(&demand, missing, mixed);
    assert_eq!(starts(0, true), [(1, plain.clone()), (2, run.clone())]);
    assert_eq!(
        starts(1, true),
        [(1, plain.clone()), (2, run.clone()), (3, plain.clone())]
    );
    assert_eq!(starts(0, false), [(0, run.clone())]);
    assert_eq!(starts(1, false), [(0, plain), (1, run)]);
}

/// An older plain macOS job is ahead of a macOS run, and the Mac has a slot whenever
/// one is asked for. Both are served, the job first. No Linux runner starts for the
/// job, and each of the two costs one warm runner at most.
#[tokio::test]
async fn an_older_job_for_the_mac_and_the_run_behind_it_are_both_served() -> Result<()> {
    let mut wrong = Vec::new();
    for placement in ["machines_first", "host_first"] {
        let (fleet, _) = mixed(1).await?;
        let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
        an_older_job_and_a_younger_run(database, "x64", "macos").await?;
        sql(
            database,
            &format!(
                "UPDATE runner_pools SET idle_timeout_minutes=100000000 WHERE id='pool-gh';
                 UPDATE pool_execution_profiles SET placement='{placement}' WHERE pool_id='pool-gh';
                 UPDATE workflow_jobs SET labels='[\"{LABEL}\",\"macos\"]' WHERE id=2000;"
            ),
        )
        .await?;
        seen_listening(setup).await?;
        mac(setup, 2);
        let on_the_mac = "SELECT COUNT(*) FROM runners WHERE pool_id='pool-gh' AND provider='tart' AND target_run_id IS ";
        let mut served = (0, 0);
        for pass in 1..=30 {
            round(&fleet).await?;
            let plain = number(database, &format!("{on_the_mac}NULL")).await?;
            if plain > 0 && served.0 == 0 {
                served.0 = pass;
                // The job is done, and its runner with it.
                sql(
                    database,
                    "UPDATE workflow_jobs SET status='completed',conclusion='success',completed_at=unixepoch()*1000,updated_at=unixepoch()*1000 WHERE id=2000;
                     UPDATE runners SET status='deleted',deleted_at=unixepoch()*1000,updated_at=unixepoch()*1000 WHERE pool_id='pool-gh' AND provider='tart';",
                )
                .await?;
                a_slot_is_free(setup);
            }
            if number(database, &format!("{on_the_mac}NOT NULL")).await? > 0 {
                served.1 = pass;
                break;
            }
        }
        let linux = number(
            database,
            "SELECT COUNT(*) FROM runners WHERE pool_id='pool-gh' AND provider!='tart'",
        )
        .await?;
        if served.0 == 0 || served.1 <= served.0 || linux > 2 {
            wrong.push(format!(
                "{placement}: the job in pass {}, the run in pass {}, {linux} Linux runners",
                served.0, served.1
            ));
        }
        fleet.finish().await?;
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    Ok(())
}

/// The Mac's one slot goes round every 48 minutes, and another pool wants it all the
/// time. The run starts nevertheless: its place is kept for longer each time.
#[tokio::test]
async fn a_slow_line_for_the_mac_still_serves_the_run() -> Result<()> {
    let (fleet, _) = mixed(1).await?;
    let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
    sql(
        database,
        &format!(
            "UPDATE runner_pools SET idle_timeout_minutes=100000000 WHERE id='pool-gh'; {}{}{}",
            mac_only(),
            run(100, "pull_request", "topic"),
            job_on(1000, 100, 20, "macos")
        ),
    )
    .await?;
    seen_listening(setup).await?;
    mac(setup, 0);
    let mut started = None;
    for pass in 1..=80 {
        if pass % 8 == 0 {
            a_slot_comes_free(setup).await?;
        }
        round(&fleet).await?;
        setup.app.kept_places.age(6);
        if rows_in_service(database, "pool-gh", Some(100)).await? > 0 {
            started = Some(pass);
            break;
        }
    }
    let plain = plain_ever(database).await?;
    assert!(
        started.is_some() && plain <= 3,
        "the run started in pass {started:?} of 80, {plain} plain runners so far"
    );
    fleet.finish().await
}

/// The start requests for `run` in `pool` that wait for a machine.
async fn requests(database: &SqlitePool, pool: &str, run: i64) -> Result<Vec<String>> {
    Ok(sqlx::query_scalar(
        "SELECT i.id FROM workload_intents i JOIN runners r ON r.id=i.workload_id
          WHERE i.status='queued' AND i.pool_id=? AND r.target_run_id=? ORDER BY i.id",
    )
    .bind(pool)
    .bind(run)
    .fetch_all(database)
    .await?)
}

/// The run keeps a place here for the Mac, and a request of it still waits for a
/// machine in another pool, for no job that one counts (#439). The request covers no
/// job, so the run keeps its place, and it goes once the Mac starts the runner.
#[tokio::test]
async fn a_run_keeps_its_place_while_its_request_waits_in_another_pool() -> Result<()> {
    let (fleet, warm) = mixed(2).await?;
    let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
    // The request is made here, for a job of the machine's platform, and moved.
    sql(
        database,
        &format!(
            "UPDATE runner_pools SET idle_timeout_minutes=100000000 WHERE id='pool-gh';
             UPDATE pool_execution_profiles SET placement='machines' WHERE pool_id='pool-gh';
             UPDATE host_resource_domains SET cpu_millis=0 WHERE host_id='{HOST}'; {}{}",
            run(100, "pull_request", "topic"),
            job_on(1000, 100, 20, "x64")
        ),
    )
    .await?;
    fleet.pass().await?;
    let made = requests(database, "pool-gh", 100).await?;
    assert_eq!(made.len(), 1, "the setup: a request waits for the machine");
    sql(database, &pool("other", 5, 30)).await?;
    switch(database, true).await?;
    same_request_in(database, &made[0], "other").await?;
    gridops_core::fleet::service::FleetService::new(database.clone())
        .withdraw_queued(&made[0], "test", "The test moved it.")
        .await?;
    sql(
        database,
        &format!(
            "UPDATE workflow_jobs SET labels='[\"{}\",\"macos\"]' WHERE id=1000;
             UPDATE runner_pools SET max_count=1 WHERE id='pool-gh';
             UPDATE pool_execution_profiles SET placement='machines_first' WHERE pool_id='pool-gh';",
            per_run(100)
        ),
    )
    .await?;
    assert!(!removed(database, &warm).await?, "the setup: a warm runner");
    seen_listening(setup).await?;
    mac(setup, 0);
    for pass in 1..=5 {
        round(&fleet).await?;
        assert_eq!(
            (
                removed(database, &warm).await?,
                setup.app.kept_places.run("pool-gh"),
                plain_ever(database).await?,
                requests(database, "other", 100).await?.len(),
            ),
            (true, Some(100), 1, 1),
            "pass {pass}: (the warm runner is gone, the run that keeps its place, plain runners so far, requests elsewhere)"
        );
    }
    a_slot_is_free(setup);
    for _ in 0..2 {
        round(&fleet).await?;
    }
    assert_eq!(
        (
            rows_in_service(database, "pool-gh", Some(100)).await?,
            rows_in_service(database, "other", Some(100)).await?,
        ),
        (1, 0),
        "the run's runners (on the Mac, in the other pool)"
    );
    fleet.finish().await
}

/// [`mixed`] with a second platform, Linux on arm64, whose machine is full. The
/// built-in host does macOS only.
async fn with_a_full_second_machine(max: i64) -> Result<(Fleet, String)> {
    let (fleet, warm) = mixed(max).await?;
    let database = &fleet.setup.app.database;
    add_platform(database, false, 0).await?;
    linux_off_the_built_in_host(database).await?;
    sql(
        database,
        "UPDATE runner_pools SET idle_timeout_minutes=100000000 WHERE id='pool-gh';
         UPDATE pool_execution_profiles SET placement='machines_first' WHERE pool_id='pool-gh';",
    )
    .await?;
    Ok((fleet, warm))
}

/// Run 100 waits for the Mac, which has no slot, and the pool, now with one place,
/// gives up its warm runner for it.
async fn the_mac_run_keeps_the_place(fleet: &Fleet, warm: &str) -> Result<()> {
    let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
    sql(
        database,
        &format!(
            "UPDATE runner_pools SET max_count=1 WHERE id='pool-gh'; {}{}",
            run(100, "pull_request", "topic"),
            job_on(1000, 100, 20, "macos")
        ),
    )
    .await?;
    seen_listening(setup).await?;
    mac(setup, 0);
    fleet.pass().await?;
    assert!(
        removed(database, warm).await?,
        "the setup: the warm runner goes"
    );
    assert_eq!(
        setup.app.kept_places.run("pool-gh"),
        Some(100),
        "the setup: the run for the Mac keeps the place"
    );
    // The next pass first asks the machines to clean up. This one is done before the
    // pass gets to the pool.
    fleet.fresh().await?;
    crate::fleet::tick(&setup.app).await?;
    machine_works(fleet).await?;
    let places = gridops_core::pool_places(database, "pool-gh").await?;
    assert_eq!(
        (places.for_a_run, places.coming_back),
        (1, 0),
        "the setup: the place is free"
    );
    Ok(())
}

/// A younger run's request waits for a full machine of another platform while an older
/// run's place is kept: made before that, or while the pool had another place for a
/// time. The machine then has room, but the place is not the younger run's.
#[tokio::test]
async fn a_kept_place_goes_to_no_waiting_request_of_a_younger_run() -> Result<()> {
    let younger = format!(
        "{}{}",
        run(400, "pull_request", "topic"),
        job_on(4000, 400, 2, "arm64")
    );
    for asked_before in [true, false] {
        let (fleet, warm) = with_a_full_second_machine(2).await?;
        let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
        if asked_before {
            sql(database, &younger).await?;
            fleet.pass().await?;
        } else {
            the_mac_run_keeps_the_place(&fleet, &warm).await?;
            sql(
                database,
                &format!(
                    "UPDATE runner_pools SET min_count=0,desired_count=0,max_count=2 WHERE id='pool-gh'; {younger}"
                ),
            )
            .await?;
            fleet.pass().await?;
        }
        assert_eq!(
            requests(database, "pool-gh", 400).await?.len(),
            1,
            "the setup, asked before {asked_before}: the younger run's request waits for the full machine"
        );
        if asked_before {
            the_mac_run_keeps_the_place(&fleet, &warm).await?;
        } else {
            sql(
                database,
                "UPDATE runner_pools SET max_count=1 WHERE id='pool-gh'",
            )
            .await?;
            fleet.pass().await?;
        }
        // The other machine has room before the next pass.
        sql(
            database,
            &format!(
                "UPDATE host_resource_domains SET cpu_millis=8000 WHERE host_id='{SECOND_HOST}'"
            ),
        )
        .await?;
        machines_take_requests(&fleet).await?;
        a_slot_is_free(setup);
        for _ in 0..2 {
            whole_pass(setup, Some(&fleet)).await?;
        }
        assert_eq!(
            (
                rows_in_service(database, "pool-gh", Some(100)).await?,
                number(
                    database,
                    "SELECT COUNT(*) FROM workload_placements p JOIN runners r ON r.id=p.workload_id
                      WHERE r.target_run_id=400",
                )
                .await?,
            ),
            (1, 0),
            "asked before {asked_before}: (the older run's runners, the younger run's that a machine took)"
        );
        fleet.finish().await?;
    }
    Ok(())
}

/// The request of a run with an earlier turn stays: that run goes first, also into the
/// place kept for the one behind it.
#[tokio::test]
async fn a_kept_place_withdraws_no_request_of_an_earlier_run() -> Result<()> {
    let (fleet, warm) = with_a_full_second_machine(2).await?;
    let database = &fleet.setup.app.database;
    sql(
        database,
        &format!(
            "{}{}",
            run(400, "pull_request", "topic"),
            job_on(4000, 400, 30, "arm64")
        ),
    )
    .await?;
    fleet.pass().await?;
    let earlier = requests(database, "pool-gh", 400).await?;
    assert_eq!(
        earlier.len(),
        1,
        "the setup: a request waits for the full machine"
    );
    the_mac_run_keeps_the_place(&fleet, &warm).await?;
    for pass in 1..=2 {
        assert_eq!(
            requests(database, "pool-gh", 400).await?,
            earlier,
            "before pass {pass}"
        );
        fleet.pass().await?;
    }
    fleet.finish().await
}

/// Beside the kept place the pool has one more, and both its machines are full. The
/// next run's request waits for that place. A job behind it, plain or of another run,
/// makes none: it would only be withdrawn, and made again in every pass.
#[tokio::test]
async fn no_more_requests_wait_beside_a_kept_place_than_the_pool_has_other_places() -> Result<()> {
    for plain in [false, true] {
        let (fleet, warm) = with_a_full_second_machine(1).await?;
        let database = &fleet.setup.app.database;
        the_mac_run_keeps_the_place(&fleet, &warm).await?;
        sql(
            database,
            &format!(
                "UPDATE runner_pools SET min_count=0,desired_count=0,max_count=2 WHERE id='pool-gh';
                 UPDATE host_resource_domains SET cpu_millis=0 WHERE host_id='{HOST}'; {}{}{}{}",
                run(400, "pull_request", "topic"),
                job_on(4000, 400, 9, "arm64"),
                run(500, "pull_request", "topic"),
                if plain {
                    job(5000, 500, 5, &format!("{LABEL}\",\"x64"))
                } else {
                    job_on(5000, 500, 5, "x64")
                }
            ),
        )
        .await?;
        for pass in 1..=3 {
            fleet.pass().await?;
            assert_eq!(
                (
                    requests(database, "pool-gh", 400).await?.len(),
                    number(database, "SELECT COUNT(*) FROM runners").await?,
                ),
                (1, 2),
                "the last job is plain: {plain}, pass {pass}: (requests of the next run, runners so far with the warm one)"
            );
        }
        fleet.finish().await?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// The jobs behind a kept place
// ---------------------------------------------------------------------------

/// The same with plain jobs only: the first one's request waits for the one other place,
/// and the second makes none, though its machine is another one. So it is while a third
/// place is on its way back.
#[tokio::test]
async fn no_more_plain_requests_wait_beside_a_kept_place_than_there_are_other_places() -> Result<()>
{
    for coming_back in [false, true] {
        let (fleet, _) = mixed_with(2, 2).await?;
        let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
        add_platform(database, false, 0).await?;
        linux_off_the_built_in_host(database).await?;
        sql(
            database,
            &format!(
                "UPDATE runner_pools SET idle_timeout_minutes=100000000 WHERE id='pool-gh';
                 UPDATE pool_execution_profiles SET placement='machines_first' WHERE pool_id='pool-gh'; {}{}",
                run(100, "pull_request", "topic"),
                job_on(1000, 100, 20, "macos")
            ),
        )
        .await?;
        seen_listening(setup).await?;
        mac(setup, 0);
        round(&fleet).await?;
        round(&fleet).await?;
        assert_eq!(setup.app.kept_places.run("pool-gh"), Some(100), "the setup");
        // The other warm runner leaves too. Its place comes back at once, or later.
        sql(
            database,
            "UPDATE runners SET status='deleted',deleted_at=unixepoch()*1000,updated_at=unixepoch()*1000 WHERE pool_id='pool-gh' AND deleted_at IS NULL",
        )
        .await?;
        if !coming_back {
            fleet.fresh().await?;
            crate::fleet::tick(&setup.app).await?;
            machine_works(&fleet).await?;
        }
        let places = gridops_core::pool_places(database, "pool-gh").await?;
        assert_eq!(places.coming_back, i64::from(coming_back), "the setup");
        sql(
            database,
            &format!(
                "UPDATE runner_pools SET min_count=0,desired_count=0,max_count=2+{} WHERE id='pool-gh';
                 UPDATE host_resource_domains SET cpu_millis=0 WHERE host_id='{HOST}'; {}{}{}",
                i64::from(coming_back),
                run(200, "pull_request", "topic"),
                job(2000, 200, 9, &format!("{LABEL}\",\"arm64")),
                job(2001, 200, 5, &format!("{LABEL}\",\"x64"))
            ),
        )
        .await?;
        for pass in 1..=2 {
            fleet.pass().await?;
            assert_eq!(
                plain_ever(database).await?,
                3,
                "a third place on its way back: {coming_back}, pass {pass}: plain runners so far with the warm ones"
            );
        }
        fleet.finish().await?;
    }
    Ok(())
}

/// Three places are on their way back: one is kept for the run on the Mac, the next run
/// waits for another, and the third is left for the request of the plain job behind them.
/// It stays: made anew, it would lose its turn at the machine (#453).
#[tokio::test]
async fn a_place_kept_and_on_its_way_back_is_taken_from_no_plain_request_twice() -> Result<()> {
    let (fleet, _) = mixed_with(3, 4).await?;
    let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
    add_platform(database, false, 0).await?;
    linux_off_the_built_in_host(database).await?;
    sql(
        database,
        &format!(
            "UPDATE runner_pools SET idle_timeout_minutes=100000000 WHERE id='pool-gh';
             UPDATE pool_execution_profiles SET placement='machines_first' WHERE pool_id='pool-gh'; {}{}",
            run(300, "pull_request", "topic"),
            job(3000, 300, 2, &format!("{LABEL}\",\"arm64"))
        ),
    )
    .await?;
    fleet.pass().await?;
    let asked: Vec<(String, String)> = sqlx::query_as(
        "SELECT id,workload_id FROM workload_intents WHERE pool_id='pool-gh' AND status='queued'",
    )
    .fetch_all(database)
    .await?;
    let [(request, runner)] = asked.as_slice() else {
        anyhow::bail!("the setup: one request waits for the full machine: {asked:?}");
    };
    sql(
        database,
        &format!(
            "UPDATE runner_pools SET min_count=0,desired_count=0,max_count=3 WHERE id='pool-gh'; {}{}{}{}",
            run(100, "pull_request", "topic"),
            job_on(1000, 100, 20, "macos"),
            run(200, "pull_request", "topic"),
            job_on(2000, 200, 10, "x64")
        ),
    )
    .await?;
    seen_listening(setup).await?;
    mac(setup, 0);
    fleet.pass().await?;
    assert_eq!(setup.app.kept_places.run("pool-gh"), Some(100), "the setup");
    // The others leave as well, and the job's request waits, as if made just before.
    sql(
        database,
        &format!(
            "UPDATE runners SET status='deleted',deleted_at=unixepoch()*1000,updated_at=unixepoch()*1000
               WHERE pool_id='pool-gh' AND deleted_at IS NULL AND id!='{runner}';
             UPDATE runners SET status='starting',failure_reason=NULL,deleted_at=NULL WHERE id='{runner}';
             UPDATE workload_intents SET status='queued',reason_code=NULL WHERE id='{request}';
             UPDATE fleet_operations SET status='queued',reason_code=NULL WHERE id='{request}';"
        ),
    )
    .await?;
    let places = gridops_core::pool_places(database, "pool-gh").await?;
    assert_eq!(
        (places.for_a_run, places.coming_back, places.plain_requests),
        (0, 3, 1),
        "the setup: (free, on their way back, plain requests)"
    );
    // Only then does the first run wait for its place, and not for the Mac.
    a_slot_is_free(setup);
    fleet.pass().await?;
    let status: String = sqlx::query_scalar("SELECT status FROM workload_intents WHERE id=?")
        .bind(request)
        .fetch_one(database)
        .await?;
    assert_eq!(status, "queued", "the plain job's request");
    fleet.finish().await
}

/// Two warm runners, and the Mac is full. One makes way for the run on the Mac, which
/// keeps the place, and the other for the younger run, which starts on the machine.
/// The first run keeps its place meanwhile and gets the Mac's next slot.
#[tokio::test]
async fn a_warm_runner_makes_way_for_a_run_behind_a_kept_place() -> Result<()> {
    let (fleet, _) = mixed_with(2, 2).await?;
    let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
    linux_off_the_built_in_host(database).await?;
    sql(
        database,
        &format!(
            "UPDATE runner_pools SET idle_timeout_minutes=100000000 WHERE id='pool-gh'; {}{}{}{}",
            run(100, "pull_request", "topic"),
            job_on(1000, 100, 20, "macos"),
            run(200, "pull_request", "topic"),
            job_on(2000, 200, 5, "x64")
        ),
    )
    .await?;
    seen_listening(setup).await?;
    mac(setup, 0);
    for _ in 0..8 {
        round(&fleet).await?;
    }
    assert_eq!(
        (
            rows_in_service(database, "pool-gh", Some(200)).await?,
            setup.app.kept_places.run("pool-gh"),
            plain_ever(database).await?,
        ),
        (1, Some(100), 2),
        "(the younger run's runners, the run that keeps a place, plain runners so far)"
    );
    a_slot_is_free(setup);
    for _ in 0..2 {
        round(&fleet).await?;
    }
    assert_eq!(rows_in_service(database, "pool-gh", Some(100)).await?, 1);
    fleet.finish().await
}

/// The same for a plain job behind the kept place that the other warm runner can't
/// take, for it asks for another platform. Its runner is the last one started.
#[tokio::test]
async fn a_warm_runner_makes_way_for_a_plain_job_behind_a_kept_place() -> Result<()> {
    let (fleet, _) = mixed_with(2, 2).await?;
    let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
    add_platform(database, false, 8000).await?;
    linux_off_the_built_in_host(database).await?;
    sql(
        database,
        &format!(
            "UPDATE runner_pools SET idle_timeout_minutes=100000000 WHERE id='pool-gh';
             UPDATE pool_execution_profiles SET placement='machines_first' WHERE pool_id='pool-gh'; {}{}{}{}",
            run(100, "pull_request", "topic"),
            job_on(1000, 100, 20, "macos"),
            run(200, "pull_request", "topic"),
            job(2000, 200, 5, &format!("{LABEL}\",\"arm64"))
        ),
    )
    .await?;
    seen_listening(setup).await?;
    mac(setup, 0);
    for _ in 0..10 {
        round(&fleet).await?;
    }
    assert_eq!(
        (
            number(
                database,
                &format!(
                    "SELECT COUNT(*) FROM workload_placements p JOIN runners r ON r.id=p.workload_id
                      WHERE p.host_id='{SECOND_HOST}' AND r.target_run_id IS NULL"
                ),
            )
            .await?,
            setup.app.kept_places.run("pool-gh"),
            plain_ever(database).await?,
        ),
        (1, Some(100), 3),
        "(plain runners on the other machine, the run that keeps a place, plain runners so far)"
    );
    fleet.finish().await
}

/// The younger run is for the built-in Docker host, which has room. The place a warm
/// runner leaves for it on a machine is not kept besides: the pool keeps one, and the
/// older run's stays.
#[tokio::test]
async fn a_second_run_for_the_host_takes_no_kept_place_from_the_first() -> Result<()> {
    let (fleet, _) = warm_fleet(0, 2, 0).await?;
    let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
    switch(database, true).await?;
    let (own, other) = architectures();
    sql(
        database,
        &format!(
            "UPDATE fleet_hosts SET architecture='{other}';
             UPDATE host_backends SET architecture='{other}',capabilities_json=json_set(capabilities_json,'$.architecture','{other}');
             UPDATE pool_execution_profiles SET architecture='{other}',placement='machines_first' WHERE pool_id='pool-gh';
             UPDATE runner_pools SET min_count=2,desired_count=2,idle_timeout_minutes=100000000,
                 providers='[\"docker\",\"tart\"]',tart_image='base' WHERE id='pool-gh';"
        ),
    )
    .await?;
    setup.manager.tart_gate.add_permits(50);
    setup.manager.refuse_docker.store(true, Ordering::SeqCst);
    for _ in 0..4 {
        round(&fleet).await?;
    }
    assert_eq!(
        plain_ever(database).await?,
        2,
        "the setup: two warm runners"
    );
    setup.manager.refuse_docker.store(false, Ordering::SeqCst);
    mac(setup, 0);
    sql(
        database,
        &format!(
            "{}{}",
            run(100, "pull_request", "topic"),
            job_on(1000, 100, 20, "macos")
        ),
    )
    .await?;
    for _ in 0..3 {
        round(&fleet).await?;
    }
    assert_eq!(setup.app.kept_places.run("pool-gh"), Some(100), "the setup");
    sql(
        database,
        &format!(
            "{}{}",
            run(200, "pull_request", "topic"),
            job_on(2000, 200, 5, own)
        ),
    )
    .await?;
    for pass in 1..=6 {
        round(&fleet).await?;
        assert_eq!(
            setup.app.kept_places.run("pool-gh"),
            Some(100),
            "pass {pass}: the run that keeps a place"
        );
    }
    assert_eq!(
        (
            rows_in_service(database, "pool-gh", Some(200)).await?,
            plain_ever(database).await?
        ),
        (1, 2),
        "(the younger run's runners, plain runners so far)"
    );
    a_slot_is_free(setup);
    for _ in 0..2 {
        round(&fleet).await?;
    }
    assert_eq!(rows_in_service(database, "pool-gh", Some(100)).await?, 1);
    fleet.finish().await
}

/// One warm runner fills the desired count of 1 beside the kept place, and the plain
/// job is behind the last run. It is served all the same: the warm runner, which can't
/// take it, makes way.
#[tokio::test]
async fn a_plain_job_behind_a_kept_place_needs_no_higher_desired_count() -> Result<()> {
    let (fleet, _) = mixed_with(2, 2).await?;
    let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
    the_machine_has_the_other_architecture(database).await?;
    sql(
        database,
        &format!(
            "UPDATE runner_pools SET idle_timeout_minutes=100000000 WHERE id='pool-gh'; {}{}",
            run(100, "pull_request", "topic"),
            job_on(1000, 100, 20, "macos")
        ),
    )
    .await?;
    seen_listening(setup).await?;
    mac(setup, 0);
    round(&fleet).await?;
    assert_eq!(setup.app.kept_places.run("pool-gh"), Some(100), "the setup");
    sql(
        database,
        &format!(
            "UPDATE runner_pools SET min_count=1,desired_count=1 WHERE id='pool-gh'; {}{}",
            run(200, "pull_request", "topic"),
            job(2000, 200, 5, &format!("{LABEL}\",\"{}", architectures().0))
        ),
    )
    .await?;
    for _ in 0..8 {
        round(&fleet).await?;
    }
    assert_eq!(
        (
            setup.manager.starts("docker").len(),
            setup.app.kept_places.run("pool-gh")
        ),
        (1, Some(100)),
        "(plain runners on the built-in Docker host, the run that keeps a place)"
    );
    fleet.finish().await
}

/// The plain runner behind a kept place has its place on a machine only once that has
/// proved the warm runner gone. Until then no request is made for it, which a machine
/// would put into the kept place: the Mac's slot comes just then, and is the run's.
#[tokio::test]
async fn a_plain_job_waits_for_its_own_place_and_not_in_the_kept_one() -> Result<()> {
    let (fleet, runners) = mixed_with(2, 2).await?;
    let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
    add_platform(database, false, 8000).await?;
    linux_off_the_built_in_host(database).await?;
    sql(
        database,
        &format!(
            "UPDATE runner_pools SET idle_timeout_minutes=100000000 WHERE id='pool-gh';
             UPDATE pool_execution_profiles SET placement='machines_first' WHERE pool_id='pool-gh'; {}{}{}{}",
            run(100, "pull_request", "topic"),
            job_on(1000, 100, 20, "macos"),
            run(200, "pull_request", "topic"),
            job(2000, 200, 5, &format!("{LABEL}\",\"arm64"))
        ),
    )
    .await?;
    seen_listening(setup).await?;
    mac(setup, 0);
    let mut gone = 0;
    for _ in 0..8 {
        fleet.pass().await?;
        gone = 0;
        for runner in &runners {
            gone += usize::from(removed(database, runner).await?);
        }
        if gone == 2 {
            break;
        }
        machine_works(&fleet).await?;
        later(database, 3).await?;
        seen_listening(setup).await?;
    }
    assert_eq!(gone, 2, "the setup: the second warm runner goes too");
    fleet.pass().await?;
    machines_take_requests(&fleet).await?;
    assert_eq!(
        plain_ever(database).await?,
        2,
        "plain runners asked for while the place is on its way back"
    );
    a_slot_is_free(setup);
    whole_pass(setup, Some(&fleet)).await?;
    assert_eq!(rows_in_service(database, "pool-gh", Some(100)).await?, 1);
    for _ in 0..3 {
        round(&fleet).await?;
    }
    assert_eq!(on_the_second_machine(database).await?, 1, "the plain job");
    fleet.finish().await
}

// ---------------------------------------------------------------------------
// A start that can't be made ends no other
// ---------------------------------------------------------------------------

/// Plain runners of `pool-gh` that the second machine has taken.
async fn on_the_second_machine(database: &SqlitePool) -> Result<i64> {
    number(
        database,
        &format!(
            "SELECT COUNT(*) FROM workload_placements p JOIN runners r ON r.id=p.workload_id
              WHERE p.host_id='{SECOND_HOST}' AND r.target_run_id IS NULL"
        ),
    )
    .await
}

/// Plain runners of `pool-gh` so far on the Mac, and on the first machine.
async fn on_the_mac_and_the_machine(database: &SqlitePool) -> Result<(i64, i64)> {
    let mac = number(
        database,
        "SELECT COUNT(*) FROM runners WHERE pool_id='pool-gh' AND target_run_id IS NULL AND provider='tart'",
    )
    .await?;
    let machine = format!(
        "SELECT COUNT(*) FROM workload_placements p JOIN runners r ON r.id=p.workload_id
          WHERE p.host_id='{HOST}' AND r.target_run_id IS NULL"
    );
    Ok((mac, number(database, &machine).await?))
}

/// Plain jobs for the Mac and a run for it, and the Mac is full or out of reach. A plain
/// Linux job behind them starts on the machine, which has room. So it is with the run
/// ahead of the first job, and with as many jobs for the Mac as the pool may have
/// runners. One Linux runner starts, also where the pool has a minimum of one.
#[tokio::test]
async fn a_job_for_the_mac_that_cant_start_stops_no_linux_job() -> Result<()> {
    let mut wrong = Vec::new();
    for (away, run_waits_for, for_the_mac, max, minimum) in [
        (false, 20, 1, 4, 0),
        (true, 20, 1, 4, 0),
        (false, 40, 1, 4, 0),
        (false, 20, 2, 2, 0),
        (false, 20, 1, 4, 1),
    ] {
        let (fleet, _) = mixed_with(0, max).await?;
        let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
        linux_off_the_built_in_host(database).await?;
        let jobs = (0..for_the_mac)
            .map(|index| job(2000 + index, 200, 30, &format!("{LABEL}\",\"macos")))
            .collect::<String>();
        sql(
            database,
            &format!(
                "UPDATE runner_pools SET min_count={minimum},desired_count={minimum} WHERE id='pool-gh'; {}{jobs}{}{}{}",
                run(200, "pull_request", "topic"),
                job(2900, 200, 10, &format!("{LABEL}\",\"x64")),
                run(100, "pull_request", "topic"),
                job_on(1000, 100, run_waits_for, "macos")
            ),
        )
        .await?;
        mac(setup, 0);
        setup.manager.tart_down.store(away, Ordering::SeqCst);
        for _ in 0..3 {
            round(&fleet).await?;
        }
        let started = on_the_mac_and_the_machine(database).await?;
        if started != (0, 1) {
            wrong.push(format!(
                "the Mac is away: {away}, the run waits for {run_waits_for} minutes, {for_the_mac} jobs for the Mac, minimum {minimum}: \
                 (plain runners on the Mac, on the machine) is {started:?}"
            ));
        }
        fleet.finish().await?;
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    Ok(())
}

/// The only plain job is for the Mac, which is full. The pool's minimum is refilled
/// nevertheless, but no runner starts that only the job's share of the desired count
/// asks for: it could not take the job.
#[tokio::test]
async fn a_job_for_the_mac_that_cant_start_leaves_the_pool_its_minimum() -> Result<()> {
    for minimum in [0, 1] {
        let (fleet, _) = mixed_with(0, 4).await?;
        let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
        linux_off_the_built_in_host(database).await?;
        sql(
            database,
            &format!(
                "UPDATE runner_pools SET min_count={minimum},desired_count={minimum},idle_timeout_minutes=100000000 WHERE id='pool-gh';
                 {}{}{}{}",
                run(200, "pull_request", "topic"),
                job(2000, 200, 30, &format!("{LABEL}\",\"macos")),
                run(100, "pull_request", "topic"),
                job_on(1000, 100, 20, "macos")
            ),
        )
        .await?;
        mac(setup, 0);
        for _ in 0..4 {
            round(&fleet).await?;
        }
        assert_eq!(
            on_the_mac_and_the_machine(database).await?,
            (0, minimum),
            "minimum {minimum}: (plain runners on the Mac, on the machine)"
        );
        fleet.finish().await?;
    }
    Ok(())
}

/// The arm64 machine is full: one arm64 run has its request waiting there, and a second
/// one waits behind it. So the plain arm64 job can't ask for it. The x64 job behind it
/// starts on the other machine.
#[tokio::test]
async fn a_job_for_a_full_platform_stops_no_job_for_another() -> Result<()> {
    let (fleet, _) = mixed_with(0, 6).await?;
    let database = &fleet.setup.app.database;
    add_platform(database, false, 0).await?;
    linux_off_the_built_in_host(database).await?;
    sql(
        database,
        &format!(
            "UPDATE pool_execution_profiles SET placement='machines_first' WHERE pool_id='pool-gh';
             {}{}{}{}{}{}{}",
            run(400, "pull_request", "topic"),
            job_on(4000, 400, 30, "arm64"),
            run(410, "pull_request", "topic"),
            job_on(4100, 410, 28, "arm64"),
            run(200, "pull_request", "topic"),
            job(2000, 200, 20, &format!("{LABEL}\",\"arm64")),
            job(2900, 200, 10, &format!("{LABEL}\",\"x64"))
        ),
    )
    .await?;
    for _ in 0..3 {
        round(&fleet).await?;
    }
    assert_eq!(
        requests(database, "pool-gh", 400).await?.len(),
        1,
        "the setup"
    );
    assert_eq!(on_the_mac_and_the_machine(database).await?, (0, 1));
    fleet.finish().await
}

/// The machine of `pool-gh`, and its warm runners, get the architecture that the built-in
/// host has not. A plain job for the host's own is one none of them can take, and
/// raises no desired count that they fill.
async fn the_machine_has_the_other_architecture(database: &SqlitePool) -> Result<()> {
    let (_, other) = architectures();
    sql(
        database,
        &format!(
            "UPDATE fleet_hosts SET architecture='{other}';
             UPDATE host_backends SET architecture='{other}',capabilities_json=json_set(capabilities_json,'$.architecture','{other}');
             UPDATE pool_execution_profiles SET architecture='{other}' WHERE pool_id='pool-gh';"
        ),
    )
    .await
}

/// Both places have a warm runner that one of the older jobs can't take, and there are
/// two of those jobs. One warm runner is needed by a third job, so the other one goes
/// and no more.
#[tokio::test]
async fn as_many_warm_runners_go_for_plain_jobs_as_no_job_needs() -> Result<()> {
    let (fleet, runners) = mixed_with(2, 2).await?;
    let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
    add_platform(database, false, 8000).await?;
    linux_off_the_built_in_host(database).await?;
    sql(
        database,
        &format!(
            "UPDATE runner_pools SET idle_timeout_minutes=100000000 WHERE id='pool-gh';
             UPDATE pool_execution_profiles SET placement='machines_first' WHERE pool_id='pool-gh'; {}{}{}{}{}{}",
            run(200, "pull_request", "topic"),
            job(2000, 200, 30, &format!("{LABEL}\",\"x64")),
            job(2001, 200, 20, &format!("{LABEL}\",\"arm64")),
            job(2002, 200, 20, &format!("{LABEL}\",\"arm64")),
            run(100, "pull_request", "topic"),
            job_on(1000, 100, 5, "x64")
        ),
    )
    .await?;
    seen_listening(setup).await?;
    for _ in 0..6 {
        round(&fleet).await?;
    }
    let mut gone = 0;
    for runner in &runners {
        gone += usize::from(removed(database, runner).await?);
    }
    assert_eq!(
        (gone, on_the_second_machine(database).await?),
        (1, 1),
        "(warm runners gone, plain runners on the other machine)"
    );
    fleet.finish().await
}

/// Both warm runners are on the built-in host. The oldest job is for the Mac, which is
/// full, and two are for a machine, as is the run behind them. The warm runner that goes
/// for the first job leaves its place to the second one, not to the run (#453).
#[tokio::test]
async fn a_place_the_first_job_cant_use_goes_to_the_next_job_before_the_run() -> Result<()> {
    let (fleet, _) = warm_fleet(0, 2, 0).await?;
    let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
    switch(database, true).await?;
    sql(
        database,
        "UPDATE runner_pools SET min_count=2,desired_count=2,idle_timeout_minutes=100000000,providers='[\"docker\",\"tart\"]',tart_image='base' WHERE id='pool-gh';
         UPDATE pool_execution_profiles SET placement='host_first' WHERE pool_id='pool-gh';",
    )
    .await?;
    for _ in 0..3 {
        fleet.pass().await?;
    }
    assert_eq!(setup.manager.starts("docker").len(), 2, "the setup");
    add_platform(database, false, 8000).await?;
    mac(setup, 0);
    let (_, other) = architectures();
    sql(
        database,
        &format!(
            "UPDATE pool_execution_profiles SET placement='machines_first' WHERE pool_id='pool-gh' AND architecture='{other}'; {}{}{}{}{}{}",
            run(200, "pull_request", "topic"),
            job(2000, 200, 30, &format!("{LABEL}\",\"macos")),
            job(2001, 200, 20, &format!("{LABEL}\",\"{other}")),
            job(2002, 200, 15, &format!("{LABEL}\",\"{other}")),
            run(100, "pull_request", "topic"),
            job_on(1000, 100, 5, other)
        ),
    )
    .await?;
    later(database, PAST_GRACE).await?;
    seen_listening(setup).await?;
    fleet.pass().await?;
    let asked = number(
        database,
        "SELECT COUNT(*) FROM workload_intents i JOIN runners r ON r.id=i.workload_id
          WHERE i.pool_id='pool-gh' AND r.target_run_id IS NULL",
    )
    .await?;
    assert_eq!(
        (
            setup.manager.removed().len(),
            asked,
            rows_in_service(database, "pool-gh", Some(100)).await?
        ),
        (2, 2, 0),
        "(warm runners gone, machine runners for the plain jobs, runners for the run)"
    );
    fleet.finish().await
}

/// A plain job behind the last run, which keeps no place, costs no warm runner: the pool
/// is full, and no run needs one.
#[tokio::test]
async fn a_plain_job_behind_the_last_run_costs_no_warm_runner() -> Result<()> {
    let fleet = with_a_kept_place().await?;
    let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
    the_machine_has_the_other_architecture(database).await?;
    setup.manager.tart_down.store(true, Ordering::SeqCst);
    assert_eq!(
        after_four_passes(&fleet).await?,
        (None, 1, 2),
        "the setup: a warm runner again, and the run waits for the Mac"
    );
    sql(
        database,
        &format!(
            "{}{}",
            run(200, "pull_request", "topic"),
            job(2000, 200, 2, &format!("{LABEL}\",\"{}", architectures().0))
        ),
    )
    .await?;
    assert_eq!(after_four_passes(&fleet).await?, (None, 1, 2));
    fleet.finish().await
}

/// A pool with room, whose desired count a warm runner fills, starts none beyond that
/// count for a plain job ahead of a run.
#[tokio::test]
async fn a_plain_job_raises_no_desired_count_in_a_pool_with_room() -> Result<()> {
    let (fleet, _) = mixed_with(1, 3).await?;
    let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
    the_machine_has_the_other_architecture(database).await?;
    let (own, other) = architectures();
    sql(
        database,
        &format!(
            "{}{}{}{}",
            run(200, "pull_request", "topic"),
            job(2000, 200, 20, &format!("{LABEL}\",\"{own}")),
            run(100, "pull_request", "topic"),
            job_on(1000, 100, 5, other)
        ),
    )
    .await?;
    seen_listening(setup).await?;
    fleet.pass().await?;
    assert_eq!(
        (
            plain_ever(database).await?,
            rows_in_service(database, "pool-gh", Some(100)).await?
        ),
        (1, 1),
        "(plain runners so far, runners for the run)"
    );
    fleet.finish().await
}

/// One place is stuck, and two requests wait for full machines: the pool's own and a
/// younger run's. The older plain job for the Mac has the place that is left, not the
/// younger run for the Mac.
#[tokio::test]
async fn a_younger_runs_request_holds_no_older_job_back_beside_a_stuck_place() -> Result<()> {
    let (fleet, warm) = with_a_full_second_machine(3).await?;
    let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
    super::place_kept::stuck(database, &warm).await?;
    sql(
        database,
        &format!(
            "UPDATE host_resource_domains SET cpu_millis=0 WHERE host_id='{HOST}'; {}{}",
            run(400, "pull_request", "topic"),
            job_on(4000, 400, 5, "arm64")
        ),
    )
    .await?;
    fleet.pass().await?;
    let places = gridops_core::pool_places(database, "pool-gh").await?;
    assert_eq!(
        (
            requests(database, "pool-gh", 400).await?.len(),
            places.plain_requests,
            places.stuck
        ),
        (1, 1, 1),
        "the setup: (the run's requests, plain ones, stuck places)"
    );
    mac(setup, 1);
    sql(
        database,
        &format!(
            "UPDATE runner_pools SET max_count=2,min_count=2,desired_count=2 WHERE id='pool-gh'; {}{}{}{}",
            run(200, "pull_request", "topic"),
            job(2000, 200, 30, &format!("{LABEL}\",\"macos")),
            run(500, "pull_request", "topic"),
            job_on(5000, 500, 2, "macos")
        ),
    )
    .await?;
    whole_pass(setup, Some(&fleet)).await?;
    assert_eq!(
        (
            on_the_mac_and_the_machine(database).await?.0,
            rows_in_service(database, "pool-gh", Some(500)).await?
        ),
        (1, 0),
        "(plain runners on the Mac, runners for the younger run)"
    );
    fleet.finish().await
}

// ---------------------------------------------------------------------------
// Jobs with more than one runner each
// ---------------------------------------------------------------------------

/// `queue_scale_factor` 2, and a pool full of warm Linux runners, one for each of the
/// older Linux jobs that nobody takes and one more. That one makes way for the run on
/// the Mac, and for no new one of its own kind, though the jobs ask for more.
#[tokio::test]
async fn a_jobs_second_runner_costs_the_run_no_place() -> Result<()> {
    let (fleet, _) = mixed_with(4, 4).await?;
    let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
    linux_off_the_built_in_host(database).await?;
    let older = (0..3)
        .map(|index| job(2000 + index, 200, 30, &format!("{LABEL}\",\"x64")))
        .collect::<String>();
    sql(
        database,
        &format!(
            "UPDATE runner_pools SET queue_scale_factor=2,idle_timeout_minutes=100000000 WHERE id='pool-gh';
             {}{older}{}{}",
            run(200, "pull_request", "topic"),
            run(100, "pull_request", "topic"),
            job_on(1000, 100, 5, "macos")
        ),
    )
    .await?;
    seen_listening(setup).await?;
    mac(setup, 2);
    for _ in 0..8 {
        round(&fleet).await?;
    }
    assert_eq!(
        (
            rows_in_service(database, "pool-gh", Some(100)).await?,
            plain_ever(database).await?
        ),
        (1, 4),
        "(runners for the run, plain runners so far)"
    );
    fleet.finish().await
}

/// `queue_scale_factor` 2 in a pool with room: once the job has its runner, the further
/// one starts too, in the same pass, though a run waits for the Mac.
#[tokio::test]
async fn a_jobs_further_runner_starts_once_the_job_has_one() -> Result<()> {
    let (fleet, _) = mixed_with(0, 4).await?;
    let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
    linux_off_the_built_in_host(database).await?;
    sql(
        database,
        &format!(
            "UPDATE runner_pools SET queue_scale_factor=2 WHERE id='pool-gh'; {}{}{}{}",
            run(200, "pull_request", "topic"),
            job(2000, 200, 30, &format!("{LABEL}\",\"x64")),
            run(100, "pull_request", "topic"),
            job_on(1000, 100, 20, "macos")
        ),
    )
    .await?;
    mac(setup, 0);
    fleet.pass().await?;
    assert_eq!(plain_ever(database).await?, 2, "plain runners started");
    fleet.finish().await
}

/// `queue_scale_factor` 2 with an older plain macOS job among the Linux ones. The idle
/// Linux runner too many makes way for it, and the new runner is for that job, not
/// one more for the Linux jobs. In a pool of repositories it is one of that job's
/// repository, which is another one here.
#[tokio::test]
async fn a_warm_runner_makes_way_for_the_kind_of_runner_the_older_job_needs() -> Result<()> {
    for repositories in [false, true] {
        let (fleet, _) = mixed_with(3, 3).await?;
        let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
        linux_off_the_built_in_host(database).await?;
        let older = (0..2)
            .map(|index| job(2000 + index, 200, 30, &format!("{LABEL}\",\"x64")))
            .collect::<String>();
        sql(
            database,
            &format!(
                "UPDATE runner_pools SET queue_scale_factor=2,idle_timeout_minutes=100000000 WHERE id='pool-gh';
                 {}{older}{}{}{}{}",
                run(200, "pull_request", "topic"),
                run(290, "pull_request", "topic"),
                job(2900, 290, 20, &format!("{LABEL}\",\"macos")),
                run(100, "pull_request", "topic"),
                job_on(1000, 100, 5, "macos")
            ),
        )
        .await?;
        if repositories {
            sql(
                database,
                "UPDATE runner_pools SET scope='repository',repository_id=10 WHERE id='pool-gh';
                 INSERT INTO runner_pool_repositories (pool_id,repository_id,created_at) VALUES ('pool-gh',10,1),('pool-gh',11,2);
                 UPDATE runners SET target_repository_id=10 WHERE pool_id='pool-gh';
                 UPDATE workflow_runs SET repository_id=11 WHERE id=290;",
            )
            .await?;
        }
        seen_listening(setup).await?;
        mac(setup, 2);
        for _ in 0..10 {
            round(&fleet).await?;
        }
        let on_the_mac: Vec<Option<i64>> = sqlx::query_scalar(
            "SELECT target_repository_id FROM runners
              WHERE pool_id='pool-gh' AND provider='tart' AND target_run_id IS NULL",
        )
        .fetch_all(database)
        .await?;
        let linux = number(
            database,
            "SELECT COUNT(*) FROM runners WHERE pool_id='pool-gh' AND provider!='tart'",
        )
        .await?;
        assert_eq!(
            (on_the_mac, linux),
            (vec![repositories.then_some(11)], 3),
            "a pool of repositories: {repositories}: (the repositories of the plain runners on the Mac so far, Linux runners so far)"
        );
        fleet.finish().await?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// How a kept place ends
// ---------------------------------------------------------------------------

/// [`mixed`], where run 100 keeps the pool's one place, free by now.
async fn with_a_kept_place() -> Result<Fleet> {
    let (fleet, warm) = mixed(1).await?;
    sql(
        &fleet.setup.app.database,
        "UPDATE runner_pools SET idle_timeout_minutes=100000000 WHERE id='pool-gh'",
    )
    .await?;
    the_mac_run_keeps_the_place(&fleet, &warm).await?;
    Ok(fleet)
}

/// After four passes: the run that keeps a place, plain runners in service and plain
/// runners so far.
async fn after_four_passes(fleet: &Fleet) -> Result<(Option<i64>, i64, i64)> {
    let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
    for _ in 0..4 {
        round(fleet).await?;
    }
    Ok((
        setup.app.kept_places.run("pool-gh"),
        rows_in_service(database, "pool-gh", None).await?,
        plain_ever(database).await?,
    ))
}

/// The run's job is cancelled. The place serves the pool's other jobs again at once.
#[tokio::test]
async fn a_cancelled_run_keeps_no_place() -> Result<()> {
    let fleet = with_a_kept_place().await?;
    let setup = &fleet.setup;
    cancel(&setup.app.database, 1000).await?;
    fleet.pass().await?;
    assert_eq!(setup.app.kept_places.run("pool-gh"), None, "after a pass");
    assert_eq!(after_four_passes(&fleet).await?, (None, 1, 2));
    fleet.finish().await
}

/// The Mac goes out of reach. The place serves the pool's other jobs, and once the Mac
/// is back, though full, the new warm runner stays until it admits the run.
#[tokio::test]
async fn a_run_keeps_no_place_for_a_mac_out_of_reach() -> Result<()> {
    let fleet = with_a_kept_place().await?;
    let setup = &fleet.setup;
    setup.manager.tart_down.store(true, Ordering::SeqCst);
    fleet.pass().await?;
    assert_eq!(setup.app.kept_places.run("pool-gh"), None, "after a pass");
    assert_eq!(after_four_passes(&fleet).await?, (None, 1, 2));
    setup.manager.tart_down.store(false, Ordering::SeqCst);
    assert_eq!(
        after_four_passes(&fleet).await?,
        (None, 1, 2),
        "the Mac is back"
    );
    fleet.finish().await
}

/// The Mac refuses the run for another reason than a lack of room, which may last. The
/// place serves the pool's other jobs, and the new warm runner stays.
#[tokio::test]
async fn a_run_keeps_no_place_for_a_mac_that_refuses_it_for_good() -> Result<()> {
    let fleet = with_a_kept_place().await?;
    let setup = &fleet.setup;
    setup.manager.tart_disk_full.store(true, Ordering::SeqCst);
    fleet.pass().await?;
    assert_eq!(setup.app.kept_places.run("pool-gh"), None, "after a pass");
    assert_eq!(after_four_passes(&fleet).await?, (None, 1, 2));
    fleet.finish().await
}

/// A second reconciler knows of no kept place and fills it with the pool's minimum.
/// The first one gives that runner up for the run too, but the time the run has goes
/// on: it is not half an hour from then.
#[tokio::test]
async fn a_place_kept_again_has_no_more_time() -> Result<()> {
    let fleet = with_a_kept_place().await?;
    let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
    setup.app.kept_places.age(20);
    let other = setup.second_reconciler().await?;
    for _ in 0..3 {
        fleet.fresh().await?;
        tokio::time::timeout(PASS_LIMIT, run_pass(&other)).await?;
        machine_works(&fleet).await?;
    }
    assert_eq!(
        rows_in_service(database, "pool-gh", None).await?,
        1,
        "the setup: the other reconciler has filled the place"
    );
    later(database, PAST_GRACE).await?;
    seen_listening(setup).await?;
    fleet.pass().await?;
    assert_eq!(
        (
            rows_in_service(database, "pool-gh", None).await?,
            setup.app.kept_places.run("pool-gh")
        ),
        (0, Some(100)),
        "the setup: that runner makes way as well"
    );
    setup.app.kept_places.age(11);
    fleet.pass().await?;
    assert_eq!(
        setup.app.kept_places.run("pool-gh"),
        None,
        "after 31 minutes"
    );
    fleet.finish().await
}

/// The run has two jobs for the Mac. The first has kept its place for 25 minutes when it
/// starts, and in the same pass the second one costs the other warm runner. That place
/// is kept for half an hour of its own.
#[tokio::test]
async fn a_runs_second_job_has_its_own_half_hour() -> Result<()> {
    let (fleet, _) = mixed_with(2, 2).await?;
    let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
    sql(
        database,
        &format!(
            "UPDATE runner_pools SET idle_timeout_minutes=100000000 WHERE id='pool-gh'; {}{}{}",
            run(100, "pull_request", "topic"),
            job_on(1000, 100, 20, "macos"),
            job_on(1001, 100, 20, "macos")
        ),
    )
    .await?;
    seen_listening(setup).await?;
    mac(setup, 0);
    for _ in 0..3 {
        round(&fleet).await?;
    }
    assert_eq!(setup.app.kept_places.run("pool-gh"), Some(100), "the setup");
    setup.app.kept_places.age(25);
    a_slot_is_free(setup);
    whole_pass(setup, Some(&fleet)).await?;
    assert_eq!(
        (
            rows_in_service(database, "pool-gh", Some(100)).await?,
            rows_in_service(database, "pool-gh", None).await?,
            setup.app.kept_places.run("pool-gh")
        ),
        (1, 0, Some(100)),
        "the setup: (the run's runners, warm ones left, the run that keeps a place)"
    );
    setup.app.kept_places.age(6);
    fleet.pass().await?;
    assert_eq!(
        setup.app.kept_places.run("pool-gh"),
        Some(100),
        "six minutes after the second job's place was left"
    );
    fleet.finish().await
}

/// Run 100 has a job for the machine as well, whose runner is up and newer than the one
/// that starts on the Mac.
async fn on_a_machine_too(database: &SqlitePool) -> Result<()> {
    sql(
        database,
        &format!(
            "{}
             INSERT INTO runners (id,pool_id,name,status,target_run_id,target_run_label,created_at,updated_at,registered_at)
               SELECT 'machines',pool_id,'machines','online',target_run_id,target_run_label,created_at+1,updated_at+1,created_at+1
                 FROM runners WHERE target_run_id=100 AND deleted_at IS NULL;
             CREATE TEMP TABLE op AS SELECT * FROM fleet_operations
               WHERE id=(SELECT id FROM workload_intents WHERE pool_id='pool-gh' LIMIT 1);
             CREATE TEMP TABLE asked AS SELECT * FROM workload_intents WHERE id=(SELECT id FROM op);
             UPDATE op SET id='machines',idempotency_key='machines';
             UPDATE asked SET id='machines',workload_id='machines',status='admitted';
             INSERT INTO fleet_operations SELECT * FROM op;
             INSERT INTO workload_intents SELECT * FROM asked;
             DROP TABLE op; DROP TABLE asked;",
            job_on(1001, 100, 19, "x64")
        ),
    )
    .await
}

/// The start on the Mac fails after the pass has read the pool's demand, which lacks
/// the run then: its runner was still starting. The run keeps its place, and nothing
/// takes it in that pass. The next one reads the run's job as waiting. So it is when the
/// run has a newer runner on a machine that takes another of its jobs (#453).
#[tokio::test]
async fn a_start_that_fails_within_a_pass_leaves_the_run_its_place() -> Result<()> {
    for another_on_a_machine in [false, true] {
        let fleet = with_a_kept_place().await?;
        let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
        let app = &setup.app;
        let read_demand = async || {
            let settled = now_millis() - 2 * MINUTE;
            gridops_core::pool_demand(database, "pool-gh", 1, settled, &app.sightings.last_shown())
                .await
        };
        let permits = setup.manager.tart_gate.forget_permits(50);
        a_slot_is_free(setup);
        fleet.pass().await?;
        assert!(app.tart.claimed(), "the setup: the start runs");
        if another_on_a_machine {
            on_a_machine_too(database).await?;
        }
        let demand = read_demand().await?;
        assert_eq!(
            demand.wanted,
            [],
            "the setup: each job of the run has a runner"
        );
        setup.manager.tart_start_drops.store(true, Ordering::SeqCst);
        setup.manager.tart_gate.add_permits(permits);
        setup.tart_start_ended().await?;

        let listed =
            manager_request::<ManagerRunners>(app, Method::GET, MANAGER_RUNNER_LIST, None).await?;
        let view = ManagerView::from_list(listed);
        let pool = load_pool(database, "pool-gh").await?.context("the pool")?;
        let kept = crate::per_run::kept_place(app, &view, &pool, true, &demand).await?;
        assert_eq!(
            kept.as_ref().map(|run| run.run_id),
            Some(100),
            "another on a machine: {another_on_a_machine}"
        );
        let mut starting =
            crate::per_run::Starting::new(&demand, crate::early_pass::PassKind::Normal, true, 1, 1);
        starting.kept_place = kept;
        let plain = [gridops_core::RunnerPurpose::Plain];
        assert!(
            !crate::per_run::has_place(app, &view, &pool, true, &plain, &mut starting).await?,
            "a runner for the pool's minimum gets the place"
        );
        if another_on_a_machine {
            // Until it does, that runner counts for the run's first job, the Mac's.
            sql(
                database,
                "UPDATE workflow_jobs SET status='in_progress',runner_name='machines',started_at=updated_at WHERE id=1001;
                 UPDATE runners SET busy=1,status='busy',current_job_id=1001 WHERE id='machines'",
            )
            .await?;
        }
        let demand = read_demand().await?;
        let kept = crate::per_run::kept_place(app, &view, &pool, true, &demand).await?;
        assert_eq!(kept.map(|run| run.run_id), Some(100), "in the next pass");
        cancel(database, 1000).await?;
        let demand = read_demand().await?;
        let kept = crate::per_run::kept_place(app, &view, &pool, true, &demand).await?;
        assert_eq!(kept, None, "once the run is cancelled");
        fleet.finish().await?;
    }
    Ok(())
}

/// The start on the Mac fails while a pass goes on that has made it, or that found it
/// running. The kept place is the run's again at once: nothing takes it in that pass.
/// Another place of the pool is free for the others all the time.
#[tokio::test]
async fn a_start_that_fails_while_the_pass_goes_on_leaves_the_run_its_place() -> Result<()> {
    for (made_in_this_pass, max) in [(true, 1), (false, 1), (true, 2), (false, 2)] {
        let what = format!("made in this pass: {made_in_this_pass}, maximum {max}");
        let fleet = with_a_kept_place().await?;
        let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
        let app = &setup.app;
        let settled = now_millis() - 2 * MINUTE;
        let shown = app.sightings.last_shown();
        let before = gridops_core::pool_demand(database, "pool-gh", 1, settled, &shown).await?;
        let permits = setup.manager.tart_gate.forget_permits(50);
        a_slot_is_free(setup);
        fleet.pass().await?;
        assert!(app.tart.claimed(), "the setup: the start runs, {what}");
        sql(
            database,
            &format!("UPDATE runner_pools SET max_count={max} WHERE id='pool-gh'"),
        )
        .await?;
        let listed =
            manager_request::<ManagerRunners>(app, Method::GET, MANAGER_RUNNER_LIST, None).await?;
        let view = ManagerView::from_list(listed);
        let pool = load_pool(database, "pool-gh").await?.context("the pool")?;

        let mut starting =
            crate::per_run::Starting::new(&before, crate::early_pass::PassKind::Normal, true, 1, 1);
        if made_in_this_pass {
            let [run @ gridops_core::RunnerPurpose::Run(target)] = before.wanted.as_slice() else {
                bail!("the pool wants {:?}", before.wanted);
            };
            starting.kept_place = Some(target.clone());
            starting.kept_turn = Some(0);
            crate::per_run::made(app, &pool, run, &mut starting);
        } else {
            starting.in_use = app.kept_places.in_use(&pool);
        }
        starting.at = 1;
        setup.manager.tart_start_drops.store(true, Ordering::SeqCst);
        setup.manager.tart_gate.add_permits(permits);
        setup.tart_start_ended().await?;
        let plain = [gridops_core::RunnerPurpose::Plain];
        assert_eq!(
            crate::per_run::has_place(app, &view, &pool, true, &plain, &mut starting).await?,
            max == 2,
            "a plain runner has a place, {what}"
        );
        fleet.finish().await?;
    }
    Ok(())
}

/// The same in whole passes. The run's start on the Mac, made in this pass or in the one
/// before, fails while the manager is asked for a younger run's runner on the built-in
/// Docker host. The pool's minimum comes last, and does not get the kept place.
#[tokio::test]
async fn a_whole_pass_leaves_the_run_its_place_when_the_start_fails_meanwhile() -> Result<()> {
    for made_in_this_pass in [true, false] {
        let fleet = with_a_kept_place().await?;
        let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
        the_machine_has_the_other_architecture(database).await?;
        let permits = setup.manager.tart_gate.forget_permits(50);
        a_slot_is_free(setup);
        if !made_in_this_pass {
            fleet.pass().await?;
            assert!(setup.app.tart.claimed(), "the setup: the start runs");
        }
        sql(
            database,
            &format!(
                "UPDATE runner_pools SET max_count=2 WHERE id='pool-gh'; {}{}",
                run(200, "pull_request", "topic"),
                job_on(2000, 200, 5, architectures().0)
            ),
        )
        .await?;
        let asked = |provider: &str| setup.manager.admissions(provider).len();
        let before = (asked("tart"), asked("docker"));
        let meet = Arc::new(tokio::sync::Barrier::new(2));
        let hold = |meet| {
            *setup
                .manager
                .admissions_meet
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = meet;
        };
        hold(Some(Arc::clone(&meet)));
        let the_start_fails = async {
            if made_in_this_pass {
                while asked("tart") == before.0 {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                meet.wait().await;
            }
            while asked("docker") == before.1 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            setup.manager.tart_start_drops.store(true, Ordering::SeqCst);
            setup.manager.tart_gate.add_permits(permits);
            let ended = setup.tart_start_ended().await;
            meet.wait().await;
            hold(None);
            ended
        };
        let (passed, ended) = tokio::time::timeout(PASS_LIMIT, async {
            tokio::join!(fleet.pass(), the_start_fails)
        })
        .await?;
        passed?;
        ended?;
        assert_eq!(
            (
                rows_in_service(database, "pool-gh", Some(200)).await?,
                rows_in_service(database, "pool-gh", Some(100)).await?,
                plain_ever(database).await?,
                setup.app.kept_places.run("pool-gh")
            ),
            (1, 0, 1, Some(100)),
            "made in this pass: {made_in_this_pass}: (runners for the younger run, for the one whose start failed, plain runners so far, the run that keeps a place)"
        );
        fleet.finish().await?;
    }
    Ok(())
}

/// A place that comes back beside the kept one is not the run's. The pool's minimum
/// lacks two runners then. None is asked for before both places are free, since a
/// machine would put it into the first one, which is the run's; then one is, for the
/// other place. So it is with the Mac full, and with a slot there, for which the run
/// only waits for its place.
#[tokio::test]
async fn a_place_that_comes_back_beside_the_kept_one_is_the_pools() -> Result<()> {
    for slots in [0, 1] {
        let (fleet, runners) = mixed_with(2, 2).await?;
        let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
        sql(
            database,
            &format!(
                "UPDATE runner_pools SET idle_timeout_minutes=100000000 WHERE id='pool-gh'; {}{}",
                run(100, "pull_request", "topic"),
                job_on(1000, 100, 20, "macos")
            ),
        )
        .await?;
        seen_listening(setup).await?;
        mac(setup, slots);
        fleet.pass().await?;
        assert_eq!(setup.app.kept_places.run("pool-gh"), Some(100), "the setup");
        // The other one leaves too, and no machine has proved either gone.
        sql(
            database,
            "UPDATE runners SET status='deleted',deleted_at=unixepoch()*1000,updated_at=unixepoch()*1000 WHERE pool_id='pool-gh' AND deleted_at IS NULL",
        )
        .await?;
        let places = gridops_core::pool_places(database, "pool-gh").await?;
        assert_eq!(places.coming_back, 2, "the setup");
        let before = i64::try_from(runners.len())?;
        for (when, expected) in [("on their way back", before), ("free", before + 1)] {
            fleet.pass().await?;
            assert_eq!(
                plain_ever(database).await?,
                expected,
                "{slots} slots free on the Mac, the places are {when}: plain runners so far"
            );
            machine_works(&fleet).await?;
        }
        setup.tart_start_ended().await?;
        fleet.finish().await?;
    }
    Ok(())
}
