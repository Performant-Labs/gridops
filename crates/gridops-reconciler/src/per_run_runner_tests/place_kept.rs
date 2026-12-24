//! The place a pool keeps for a waiting run (#409). A runner nobody can prove
//! gone holds a place against a run and, if it was plain, none against a plain
//! start. While a run waits, that difference must not hand its place to a plain
//! runner, nor leave the run waiting in a pool that could make a place.
//!
//! Whole reconciler passes on the real database file, on the fleet machine of
//! the parent module.

use gridops_core::fleet::{PlacementId, placement};

use super::blocked_starts::{
    SECOND_HOST, add_platform, heard, job_on, last_heard, number, removed, rows_in_service,
    two_provider_pool, warm_fleet, written,
};
use super::silent_machines::{add_a_way_out, another_run, one_place};
use super::*;

/// The row of plain runner `runner` went eleven minutes ago and its machine has
/// not proved it gone, though it was asked to clean it up then: it holds its
/// place, and never comes back by itself.
pub(super) async fn stuck(database: &SqlitePool, runner: &str) -> Result<()> {
    left_long_ago(database, runner).await?;
    asked_when_it_left(database).await
}

/// The row of plain runner `runner` went eleven minutes ago.
async fn left_long_ago(database: &SqlitePool, runner: &str) -> Result<()> {
    let then = now_millis() - 11 * MINUTE;
    sql(
        database,
        &format!(
            "UPDATE runners SET status='deleted',deleted_at={then},updated_at={then} WHERE id='{runner}'"
        ),
    )
    .await
}

/// A pass that asks a machine to clean up after a deleted runner did so when the
/// runner's row went, as in production, though the test has moved that time.
pub(super) async fn asked_when_it_left(database: &SqlitePool) -> Result<()> {
    sql(
        database,
        "DROP TRIGGER IF EXISTS host_commands_immutable_envelope;
         CREATE TRIGGER IF NOT EXISTS asked_when_it_left AFTER INSERT ON host_commands WHEN NEW.kind='cleanup'
           BEGIN UPDATE host_commands SET issued_at=COALESCE((SELECT gone.deleted_at FROM workload_placements placed
                   JOIN runners gone ON gone.id=placed.workload_id WHERE placed.id=NEW.placement_id),issued_at) WHERE id=NEW.id; END",
    )
    .await
}

pub(super) async fn placement_of(database: &SqlitePool, runner: &str) -> Result<PlacementId> {
    let id: String = sqlx::query_scalar("SELECT id FROM workload_placements WHERE workload_id=?")
        .bind(runner)
        .fetch_one(database)
        .await?;
    Ok(id.parse()?)
}

/// The runners of `run` that a machine has taken.
pub(super) async fn placed(database: &SqlitePool, run: i64) -> Result<i64> {
    number(
        database,
        &format!(
            "SELECT COUNT(*) FROM runners r JOIN workload_placements p ON p.workload_id=r.id
              WHERE r.target_run_id={run} AND r.deleted_at IS NULL"
        ),
    )
    .await
}

/// `pool-gh`'s start requests for plain runners that wait for a machine.
pub(super) async fn plain_requests(database: &SqlitePool) -> Result<i64> {
    number(
        database,
        "SELECT COUNT(*) FROM workload_intents i JOIN runners r ON r.id=i.workload_id
          WHERE i.pool_id='pool-gh' AND i.status='queued' AND r.target_run_id IS NULL",
    )
    .await
}

/// Passes until the warm runner `runner`, given up for run 100, has been asked
/// to clean up; then its machine proves it gone.
async fn proven_gone(fleet: &Fleet, runner: &str) -> Result<()> {
    let database = &fleet.setup.app.database;
    let placement = placement_of(database, runner).await?;
    fleet.pass().await?;
    fleet.cleaned(placement).await?;
    for _ in 0..3 {
        fleet.pass().await?;
    }
    Ok(())
}

/// Minimum 1, maximum 2: one place is stuck, the other has a warm runner that is
/// given up for the run. The pool is then short of its minimum, but the place
/// that comes free is the run's.
#[tokio::test]
async fn a_run_gets_the_place_of_the_warm_runner_though_the_minimum_is_then_short() -> Result<()> {
    let (fleet, first) = warm_fleet(1, 2, 1).await?;
    let database = &fleet.setup.app.database;
    switch(database, true).await?;
    stuck(database, &first[0]).await?;
    let (warm_runner, _) = fleet.running().await?;
    later(database, 5).await?;
    seen_listening(&fleet.setup).await?;
    another_run(database, 100, 1).await?;
    fleet.pass().await?;
    assert!(removed(database, &warm_runner).await?, "the setup");
    proven_gone(&fleet, &warm_runner).await?;
    assert_eq!(
        placed(database, 100).await?,
        1,
        "the run has no runner on a machine"
    );
    fleet.finish().await
}

/// Minimum 2, maximum 2: the replacement of the stuck runner already waits for a
/// machine when the run arrives. The place the warm runner leaves is the run's,
/// not the earlier request's.
#[tokio::test]
async fn a_plain_request_queued_before_the_run_does_not_take_the_place_kept_for_it() -> Result<()> {
    let (fleet, runners) = warm_fleet(2, 2, 2).await?;
    let database = &fleet.setup.app.database;
    switch(database, true).await?;
    stuck(database, &runners[0]).await?;
    fleet.pass().await?;
    assert_eq!(plain_requests(database).await?, 1, "the setup");
    later(database, 5).await?;
    seen_listening(&fleet.setup).await?;
    another_run(database, 100, 1).await?;
    fleet.pass().await?;
    assert!(removed(database, &runners[1]).await?, "the setup");
    proven_gone(&fleet, &runners[1]).await?;
    assert_eq!(
        placed(database, 100).await?,
        1,
        "the run has no runner on a machine"
    );
    fleet.finish().await
}

/// One place is stuck and the other runner is busy, so there is none to give up.
/// Plain jobs younger than the run must not be asked for ahead of it: when the
/// busy runner is gone, its place is the run's.
#[tokio::test]
async fn younger_plain_jobs_do_not_take_the_place_an_older_run_waits_for() -> Result<()> {
    let (fleet, runners) = warm_fleet(2, 2, 2).await?;
    let database = &fleet.setup.app.database;
    switch(database, true).await?;
    stuck(database, &runners[0]).await?;
    sql(
        database,
        &format!(
            "UPDATE runners SET status='busy',busy=1 WHERE id='{}';
             UPDATE runner_pools SET min_count=0 WHERE id='pool-gh';
             {}{}{}",
            runners[1],
            run(200, "pull_request", "topic"),
            job(2000, 200, 1, LABEL),
            job(2001, 200, 1, LABEL),
        ),
    )
    .await?;
    another_run(database, 100, 6).await?;
    for _ in 0..2 {
        fleet.pass().await?;
    }
    sql(
        database,
        &format!(
            "UPDATE runners SET status='failed',busy=0,updated_at={} WHERE id='{}'",
            now_millis(),
            runners[1]
        ),
    )
    .await?;
    fleet.pass().await?;
    proven_gone(&fleet, &runners[1]).await?;
    assert_eq!(
        placed(database, 100).await?,
        1,
        "the older run has no runner on a machine"
    );
    fleet.finish().await
}

/// A plain start on the first machine was never confirmed and the built-in host
/// replaced it, so the pool holds one more than its maximum for a run. It still
/// gives up its warm runners for the run, one at a time, until the run has a
/// place: no other pool gets the job while this one has room.
#[tokio::test]
async fn a_pool_below_zero_still_gives_up_warm_runners_for_a_run_one_at_a_time() -> Result<()> {
    let fleet = Fleet::github_autoscaling(&format!(
        "{REPOSITORIES} UPDATE runner_pools SET min_count=1,desired_count=1,max_count=2 WHERE id='pool-gh';
         UPDATE pool_execution_profiles SET placement='machines_first' WHERE pool_id='pool-gh';"
    ))
    .await?;
    let database = &fleet.setup.app.database;
    switch(database, true).await?;
    let (_, unconfirmed) = fleet.registered().await?;
    placement::set_state(database, unconfirmed, "starting", "uncertain").await?;
    sql(
        database,
        "UPDATE runner_pools SET min_count=2,desired_count=2 WHERE id='pool-gh'",
    )
    .await?;
    let quiet_pass = async || -> Result<()> {
        last_heard(database, HOST, 11).await?;
        pass(&fleet.setup).await
    };
    for _ in 0..3 {
        quiet_pass().await?;
    }
    let warm_runners =
        "SELECT COUNT(*) FROM runners r WHERE r.pool_id='pool-gh' AND r.target_run_id IS NULL
           AND r.deleted_at IS NULL AND r.status IN ('online','idle') AND r.busy=0
           AND NOT EXISTS (SELECT 1 FROM workload_placements p WHERE p.workload_id=r.id)";
    assert_eq!(
        number(database, warm_runners).await?,
        2,
        "the setup: two idle runners on the built-in host"
    );
    later(database, 5).await?;
    sql(database, &pool("ci", 5, 99)).await?;
    switch(database, true).await?;
    another_run(database, 100, 1).await?;
    quiet_pass().await?;
    assert_eq!(
        number(database, warm_runners).await?,
        1,
        "warm runners left after the first pass"
    );
    for _ in 0..3 {
        quiet_pass().await?;
    }
    assert_eq!(
        (
            rows_in_service(database, "pool-gh", Some(100)).await?,
            rows_in_service(database, "ci", Some(100)).await?
        ),
        (1, 0),
        "the run's runners (this pool, the other pool)"
    );
    fleet.finish().await
}

/// `pool-gh` with room for `max` runners, all of it held by plain runners whose
/// machine is dead and will never prove them gone: no place can come free. The
/// pool also runs on the built-in host, and keeps `kept` plain runners.
async fn no_place_left(max: i64, kept: i64) -> Result<Fleet> {
    let (fleet, runners) = warm_fleet(max, max, usize::try_from(max)?).await?;
    let database = &fleet.setup.app.database;
    switch(database, true).await?;
    for runner in &runners {
        stuck(database, runner).await?;
    }
    sql(
        database,
        &format!(
            "UPDATE pool_execution_profiles SET placement='machines_first' WHERE pool_id='pool-gh';
             UPDATE runner_pools SET min_count={kept},desired_count={kept} WHERE id='pool-gh'"
        ),
    )
    .await?;
    Ok(fleet)
}

/// A pass while the first machine has said nothing for eleven minutes.
async fn dead_machine_pass(fleet: &Fleet) -> Result<()> {
    last_heard(&fleet.setup.app.database, HOST, 11).await?;
    pass(&fleet.setup).await
}

/// Where no place can ever come free, an older run waits for nothing: the
/// younger plain job gets its runner on the built-in host, as it does when no
/// run waits.
#[tokio::test]
async fn a_run_that_can_never_get_a_place_holds_back_no_plain_job() -> Result<()> {
    let mut wrong = Vec::new();
    for max in [1, 2] {
        for run_waits in [false, true] {
            let fleet = no_place_left(max, 0).await?;
            let database = &fleet.setup.app.database;
            if run_waits {
                another_run(database, 100, 5).await?;
            }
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
                dead_machine_pass(&fleet).await?;
            }
            let started = fleet.setup.manager.starts("docker").len();
            if started != 1 {
                wrong.push(format!(
                    "maximum {max}, all stuck, a run waits: {run_waits}: {started} plain runners started"
                ));
            }
            fleet.finish().await?;
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    Ok(())
}

/// Nor does a job that still names the runner on the dead machine make its place
/// one to come: when the job ends, nothing proves the runner gone.
#[tokio::test]
async fn a_job_on_a_dead_machine_keeps_no_run_waiting_for_its_place() -> Result<()> {
    let fleet = no_place_left(1, 0).await?;
    let database = &fleet.setup.app.database;
    another_run(database, 100, 5).await?;
    sql(
        database,
        &format!(
            "{}{}{}{} UPDATE workflow_jobs SET status='in_progress',started_at=updated_at,
               runner_name=(SELECT name FROM runners WHERE pool_id='pool-gh' AND target_run_id IS NULL) WHERE id=3000",
            run(200, "pull_request", "topic"),
            job(2000, 200, 1, LABEL),
            run(300, "pull_request", "topic"),
            job(3000, 300, 30, LABEL),
        ),
    )
    .await?;
    for _ in 0..3 {
        dead_machine_pass(&fleet).await?;
    }
    assert_eq!(
        fleet.setup.manager.starts("docker").len(),
        1,
        "plain runners started"
    );
    fleet.finish().await
}

/// The same where the pool's two places are held by a stuck runner and an idle
/// one that can't make way: its machine is silent, or paused.
#[tokio::test]
async fn a_place_behind_a_machine_that_cannot_clean_up_holds_back_no_plain_job() -> Result<()> {
    let mut wrong = Vec::new();
    for paused in [false, true] {
        for run_waits in [false, true] {
            let (fleet, runners) = warm_fleet(2, 2, 2).await?;
            let database = &fleet.setup.app.database;
            switch(database, true).await?;
            stuck(database, &runners[0]).await?;
            sql(
                database,
                &format!(
                    "UPDATE pool_execution_profiles SET placement='machines_first' WHERE pool_id='pool-gh';
                     UPDATE runner_pools SET min_count=0,desired_count=0 WHERE id='pool-gh';
                     {}{}{}",
                    run(200, "pull_request", "topic"),
                    job(2000, 200, 1, LABEL),
                    job(2001, 200, 1, LABEL),
                ),
            )
            .await?;
            if run_waits {
                another_run(database, 100, 5).await?;
            }
            for _ in 0..3 {
                last_heard(database, HOST, if paused { 0 } else { 11 }).await?;
                if paused {
                    sql(
                        database,
                        &format!(
                            "UPDATE fleet_hosts SET lifecycle_state='paused',authority_expires_at=NULL WHERE id='{HOST}'"
                        ),
                    )
                    .await?;
                }
                pass(&fleet.setup).await?;
            }
            let started = fleet.setup.manager.starts("docker").len();
            if started != 1 {
                wrong.push(format!(
                    "the machine paused: {paused}, a run waits: {run_waits}: {started} plain runners started"
                ));
            }
            fleet.finish().await?;
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    Ok(())
}

/// Runs come here only because the other pool for their label is full. No place
/// can come free for them, so they cost the pool its warm runner on the built-in
/// host not once, however often that happens, and the other pool still serves
/// the run when it can.
#[tokio::test]
async fn a_run_that_can_never_get_a_place_costs_no_warm_runner() -> Result<()> {
    let mut wrong = Vec::new();
    for max in [1, 2] {
        let fleet = no_place_left(max, 1).await?;
        let database = &fleet.setup.app.database;
        for _ in 0..2 {
            dead_machine_pass(&fleet).await?;
        }
        let warm_runner: String = sqlx::query_scalar(
            "SELECT id FROM runners WHERE pool_id='pool-gh' AND deleted_at IS NULL AND status='online'",
        )
        .fetch_one(database)
        .await
        .context("the setup: a warm runner on the built-in host")?;
        sql(
            database,
            &format!(
                "{} INSERT INTO runners (id,pool_id,name,status,busy,created_at,updated_at)
                      VALUES ('taken','ci','taken','busy',1,unixepoch()*1000,unixepoch()*1000)",
                pool("ci", 1, 99)
            ),
        )
        .await?;
        switch(database, true).await?;
        for run_id in 100..103 {
            later(database, 5).await?;
            if run_id > 100 {
                cancel(database, (run_id - 1) * 10).await?;
            }
            another_run(database, run_id, 1).await?;
            for _ in 0..2 {
                dead_machine_pass(&fleet).await?;
            }
            assert_eq!(
                gridops_core::queued_job_ownership(database)
                    .await?
                    .into_iter()
                    .map(|owner| owner.pool_id)
                    .collect::<Vec<_>>(),
                ["pool-gh"],
                "maximum {max}, run {run_id}: the setup, the run falls to the pool without a place"
            );
        }
        let starts = fleet.setup.manager.starts("docker").len();
        if removed(database, &warm_runner).await? || starts != 1 {
            wrong.push(format!(
                "maximum {max}, all stuck: the warm runner went, and {starts} runners were started to keep one"
            ));
        }
        sql(
            database,
            "UPDATE runners SET status='deleted',busy=0,deleted_at=unixepoch()*1000 WHERE id='taken'",
        )
        .await?;
        for _ in 0..2 {
            dead_machine_pass(&fleet).await?;
        }
        let served = rows_in_service(database, "ci", Some(102)).await?;
        if served != 1 {
            wrong.push(format!(
                "maximum {max}: the other pool has room again and {served} runners for the run"
            ));
        }
        fleet.finish().await?;
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    Ok(())
}

/// A paused machine still sends heartbeats but has no work authority, so it
/// refuses the cleanup: giving up its warm runner would free nothing.
#[tokio::test]
async fn a_warm_runner_on_a_paused_machine_is_not_given_up_for_a_run() -> Result<()> {
    for paused in [false, true] {
        let what = format!("paused: {paused}");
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
        for _ in 0..3 {
            heard(database, HOST).await?;
            if paused {
                sql(
                    database,
                    &format!(
                        "UPDATE fleet_hosts SET lifecycle_state='paused',authority_expires_at=NULL WHERE id='{HOST}'"
                    ),
                )
                .await?;
            }
            heard(database, SECOND_HOST).await?;
            pass(&fleet.setup).await?;
        }
        assert_eq!(
            removed(database, &warm_runner).await?,
            !paused,
            "{what}: the warm runner removed"
        );
        fleet.finish().await?;
    }
    Ok(())
}

/// The place of a machine's warm runner goes to a run by the same word as to any
/// other waiting work (#405): not while the runner still connects, though its
/// container has run for minutes, nor while GitHub shows it with a job, nor
/// before passes have seen it listen for the grace period. Then it goes, and the
/// run gets its place.
#[tokio::test]
async fn a_machines_warm_runner_gives_way_to_a_run_only_by_githubs_word() -> Result<()> {
    let fleet = one_place(true).await?;
    let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
    let (warm_runner, _) = fleet.running().await?;
    later(database, 5).await?;
    another_run(database, 100, 1).await?;
    for (status, busy, minutes, when) in [
        ("offline", false, 0, "connecting"),
        (
            "offline",
            false,
            3,
            "connecting for longer than the grace period",
        ),
        ("online", true, 3, "with a job GridOps has not heard of"),
        ("online", false, 3, "first seen listening"),
        ("online", false, 1, "listening for a minute"),
    ] {
        the_clock_moves(minutes).await;
        github_shows(setup, status, busy).await?;
        fleet.pass().await?;
        assert!(!removed(database, &warm_runner).await?, "removed: {when}");
    }
    the_clock_moves(2).await;
    fleet.pass().await?;
    assert!(
        removed(database, &warm_runner).await?,
        "kept though it has listened for three minutes"
    );
    proven_gone(&fleet, &warm_runner).await?;
    assert_eq!(
        placed(database, 100).await?,
        1,
        "the run has no runner on a machine"
    );
    fleet.finish().await
}

/// A job that names the warm runner arrives while a pass waits for GitHub's
/// answer about it: the runner is not given up for the run.
#[tokio::test]
async fn a_job_that_arrives_while_github_is_asked_keeps_the_warm_runner_from_a_run() -> Result<()> {
    let fleet = one_place(true).await?;
    let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
    let (warm_runner, _) = fleet.running().await?;
    later(database, 5).await?;
    another_run(database, 100, 1).await?;
    seen_listening(setup).await?;

    let github = &setup.github_registrations;
    let held = Arc::new(tokio::sync::Barrier::new(2));
    *github
        .lookups_meet
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::clone(&held));
    let asked = || {
        github
            .runners_asked
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    };
    let arrival = async {
        while asked() == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        sql(
            database,
            &format!(
                "{}{} UPDATE workflow_jobs SET status='in_progress',started_at=updated_at,
                   runner_name=(SELECT name FROM runners WHERE id='{warm_runner}') WHERE id=2000",
                run(200, "pull_request", "topic"),
                job(2000, 200, 1, LABEL)
            ),
        )
        .await?;
        held.wait().await;
        anyhow::Ok(())
    };
    let (passed, arrived) =
        tokio::time::timeout(PASS_LIMIT, async { tokio::join!(fleet.pass(), arrival) }).await?;
    passed?;
    arrived?;
    assert_eq!(asked(), 1, "the setup: GitHub was asked about it");
    assert!(
        !removed(database, &warm_runner).await?,
        "removed with a job"
    );
    fleet.finish().await
}

/// `pool-gh`, full with two runners on its machine, seen listening for three
/// minutes, and run 100 waiting.
async fn two_warm_runners_and_a_run() -> Result<(Fleet, Vec<String>)> {
    let (fleet, runners) = warm_fleet(2, 2, 2).await?;
    let database = &fleet.setup.app.database;
    switch(database, true).await?;
    later(database, 5).await?;
    seen_listening(&fleet.setup).await?;
    another_run(database, 100, 1).await?;
    Ok((fleet, runners))
}

/// GitHub answers a question about a runner once `count` of them are asked, or
/// after two seconds.
pub(super) fn answers_wait_for(setup: &Setup, count: Option<usize>) {
    *setup
        .github_registrations
        .lookups_meet
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) =
        count.map(|count| Arc::new(tokio::sync::Barrier::new(count)));
}

pub(super) fn asked(setup: &Setup) -> usize {
    setup
        .github_registrations
        .runners_asked
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .len()
}

/// While a pass waits for GitHub's word about the warm runner, the pool's other
/// runner turns out to be gone: its place is free, or on its way back. That one
/// place is enough for the run, so the warm runner stays.
#[tokio::test]
async fn a_place_that_comes_while_github_is_asked_costs_no_warm_runner() -> Result<()> {
    let mut wrong = Vec::new();
    for free in [false, true] {
        let (fleet, runners) = two_warm_runners_and_a_run().await?;
        let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
        let (warm_runner, other) = (&runners[0], &runners[1]);
        sql(
            database,
            &format!("UPDATE runners SET status='busy',busy=1 WHERE id='{other}'"),
        )
        .await?;
        let placement = placement_of(database, other).await?;
        // The answer comes after two seconds; the change is made well before.
        answers_wait_for(setup, Some(2));
        let change = async {
            while asked(setup) == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            let now = now_millis();
            let settled = if free {
                format!(
                    "UPDATE workload_placements SET state='cleaned',local_absence_proven_at={now},delayed_starts_excluded_at={now} WHERE id='{placement}';
                     UPDATE capacity_allocations SET state='released',released_at={now} WHERE placement_id='{placement}';"
                )
            } else {
                String::new()
            };
            sql(
                database,
                &format!(
                    "UPDATE runners SET status='failed',busy=0,updated_at={now} WHERE id='{other}'; {settled}"
                ),
            )
            .await
        };
        let (passed, changed) =
            tokio::time::timeout(PASS_LIMIT, async { tokio::join!(fleet.pass(), change) }).await?;
        passed?;
        changed?;
        answers_wait_for(setup, None);
        assert_eq!(asked(setup), 1, "the setup: GitHub was asked once");
        if !free {
            fleet.pass().await?;
            fleet.cleaned(placement).await?;
        }
        for _ in 0..2 {
            fleet.pass().await?;
        }
        let result = (
            removed(database, warm_runner).await?,
            placed(database, 100).await?,
        );
        if result != (false, 1) {
            wrong.push(format!(
                "the place is free at once: {free}: (warm runner removed, the run's runners placed) is {result:?}"
            ));
        }
        fleet.finish().await?;
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    Ok(())
}

/// Two passes at once, of one process or of two, want a place for the same run.
/// The second can't have the runner the first is asking about or has claimed. It
/// takes no other for it: the place is on its way.
#[tokio::test]
async fn two_passes_at_once_give_up_one_warm_runner_for_one_place() -> Result<()> {
    let mut wrong = Vec::new();
    for two_processes in [false, true] {
        let (fleet, runners) = two_warm_runners_and_a_run().await?;
        let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
        let other = if two_processes {
            setup.second_reconciler().await?
        } else {
            setup.app.clone()
        };
        for runner in &runners {
            other.sightings.note(runner, sightings::Shown::Listening);
        }
        the_clock_moves(3).await;
        answers_wait_for(setup, Some(2));
        fleet.fresh().await?;
        tokio::time::timeout(PASS_LIMIT * 2, async {
            tokio::join!(run_pass(&setup.app), run_pass(&other))
        })
        .await?;
        let mut gone = 0;
        for runner in &runners {
            gone += i32::from(removed(database, runner).await?);
        }
        if gone != 1 {
            wrong.push(format!("two processes: {two_processes}: {gone} went"));
        }
        if two_processes {
            other.database.close().await;
        }
        fleet.finish().await?;
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    Ok(())
}

/// A runner whose row left service, but which a job names, keeps its place until
/// the job ends (#421): `GridOps` doesn't ask its machine to clean it up, so the
/// place is not on its way back. The warm runner goes for the run at once, not
/// after ten minutes. When the job is over the place is on its way back, and
/// costs no warm runner.
#[tokio::test]
async fn a_place_held_by_a_job_of_a_failed_runner_is_not_on_its_way_back() -> Result<()> {
    let mut wrong = Vec::new();
    for job_runs in [true, false] {
        let (fleet, runners) = two_warm_runners_and_a_run().await?;
        let database = &fleet.setup.app.database;
        let (warm_runner, working) = (&runners[0], &runners[1]);
        let status = if job_runs { "in_progress" } else { "completed" };
        sql(
            database,
            &format!(
                "{}{} UPDATE workflow_jobs SET status='{status}',started_at=updated_at,
                   runner_name=(SELECT name FROM runners WHERE id='{working}') WHERE id=2000;
                 UPDATE runners SET status='failed',updated_at={} WHERE id='{working}'",
                run(200, "pull_request", "topic"),
                job(2000, 200, 1, LABEL),
                now_millis()
            ),
        )
        .await?;
        for _ in 0..2 {
            fleet.pass().await?;
        }
        let cleanups = fleet
            .commands(placement_of(database, working).await?, "cleanup")
            .await?;
        assert_eq!(
            cleanups,
            i64::from(!job_runs),
            "the setup: cleanups asked for"
        );
        if removed(database, warm_runner).await? != job_runs {
            wrong.push(format!(
                "the job runs: {job_runs}: the warm runner went: {}",
                !job_runs
            ));
        }
        fleet.finish().await?;
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    Ok(())
}

/// The pool's one place is held by a runner that left service eleven minutes ago
/// and whose job still runs. The job ends some time, so the place is still one to
/// come: the older run waits for it, and the younger plain job doesn't get it,
/// neither while the job runs nor when it ends.
#[tokio::test]
async fn a_place_held_by_a_long_job_is_still_the_waiting_runs() -> Result<()> {
    let mut wrong = Vec::new();
    for status in ["failed", "deleted"] {
        let (fleet, runners) = warm_fleet(1, 1, 1).await?;
        let database = &fleet.setup.app.database;
        switch(database, true).await?;
        let working = &runners[0];
        let then = now_millis() - 11 * MINUTE;
        let deleted_at = if status == "deleted" {
            "updated_at"
        } else {
            "NULL"
        };
        sql(
            database,
            &format!(
                "UPDATE runner_pools SET min_count=0,desired_count=0 WHERE id='pool-gh';
                 {}{} UPDATE workflow_jobs SET status='in_progress',started_at=updated_at,
                   runner_name=(SELECT name FROM runners WHERE id='{working}') WHERE id=2000;
                 UPDATE runners SET status='{status}',updated_at={then} WHERE id='{working}';
                 UPDATE runners SET deleted_at={deleted_at} WHERE id='{working}';
                 {}{}",
                run(200, "pull_request", "topic"),
                job(2000, 200, 30, LABEL),
                run(300, "pull_request", "topic"),
                job(3000, 300, 1, LABEL),
            ),
        )
        .await?;
        another_run(database, 100, 5).await?;
        for round in 1..=2 {
            fleet.pass().await?;
            let plain = rows_in_service(database, "pool-gh", None).await?;
            if plain != 0 {
                wrong.push(format!(
                    "{status}, pass {round} while the job runs: {plain} plain starts"
                ));
                break;
            }
        }
        cancel(database, 2000).await?;
        proven_gone(&fleet, working).await?;
        let served = (
            placed(database, 100).await?,
            rows_in_service(database, "pool-gh", None).await?,
        );
        if served != (1, 0) {
            wrong.push(format!(
                "{status}, the job ended: (runners for the run, plain runners) is {served:?}"
            ));
        }
        fleet.finish().await?;
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    Ok(())
}

/// A long job has ended, of a runner that left service more than ten minutes ago.
/// Its machine is only now asked to clean it up, so the place is about to come
/// free: a run that arrives waits for it, and costs no warm runner.
#[tokio::test]
async fn the_place_of_a_long_job_that_ended_costs_no_warm_runner() -> Result<()> {
    let (fleet, runners) = warm_fleet(2, 2, 2).await?;
    let database = &fleet.setup.app.database;
    switch(database, true).await?;
    later(database, 5).await?;
    let (warm_runner, working) = (&runners[0], &runners[1]);
    sql(
        database,
        &format!(
            "UPDATE runner_pools SET min_count=1,desired_count=1 WHERE id='pool-gh';
             {}{} UPDATE workflow_jobs SET status='in_progress',started_at=updated_at,
               runner_name=(SELECT name FROM runners WHERE id='{working}') WHERE id=2000;",
            run(200, "pull_request", "topic"),
            job(2000, 200, 30, LABEL),
        ),
    )
    .await?;
    left_long_ago(database, working).await?;
    seen_listening(&fleet.setup).await?;
    fleet.pass().await?;
    cancel(database, 2000).await?;
    fleet.pass().await?;
    let placement = placement_of(database, working).await?;
    assert_eq!(
        fleet.commands(placement, "cleanup").await?,
        1,
        "the setup: the machine is asked to clean up"
    );
    another_run(database, 100, 1).await?;
    for round in 1..=3 {
        fleet.pass().await?;
        assert!(
            !removed(database, warm_runner).await?,
            "pass {round}: the warm runner went"
        );
        the_clock_moves(2).await;
    }
    fleet.cleaned(placement).await?;
    for _ in 0..2 {
        fleet.pass().await?;
    }
    assert_eq!(
        (
            placed(database, 100).await?,
            removed(database, warm_runner).await?
        ),
        (1, false),
        "(the run's runners placed, the warm runner went)"
    );
    fleet.finish().await
}

/// The run can only go on a machine that is full, whose warm runner GitHub has
/// not shown idle for long enough yet. The run waits for that place like any
/// other: a younger plain start, which could go on another machine, doesn't take
/// the pool's last one meanwhile.
#[tokio::test]
async fn no_plain_start_takes_the_place_while_githubs_word_is_awaited() -> Result<()> {
    let (fleet, runners) = warm_fleet(2, 2, 2).await?;
    let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
    switch(database, true).await?;
    // Full, since nobody has proved the first runner gone.
    sql(database, "UPDATE host_resource_domains SET cpu_millis=2000").await?;
    add_platform(database, false, 8000).await?;
    stuck(database, &runners[0]).await?;
    later(database, 5).await?;
    sql(
        database,
        &format!(
            "{}{}",
            run(100, "pull_request", "topic"),
            job_on(1000, 100, 5, "x64")
        ),
    )
    .await?;
    let started = async || {
        number(
            database,
            &format!(
                "SELECT COUNT(*) FROM runners WHERE pool_id='pool-gh' AND target_run_id IS NULL AND deleted_at IS NULL AND id!='{}'",
                runners[1]
            ),
        )
        .await
    };
    github_shows(setup, "online", false).await?;
    for round in 1..=2 {
        heard(database, SECOND_HOST).await?;
        fleet.pass().await?;
        assert!(
            !removed(database, &runners[1]).await?,
            "pass {round}: the setup, GitHub's word is awaited"
        );
        assert_eq!(started().await?, 0, "pass {round}: plain runners started");
    }
    the_clock_moves(3).await;
    heard(database, SECOND_HOST).await?;
    fleet.pass().await?;
    assert!(
        removed(database, &runners[1]).await?,
        "the warm runner stays"
    );
    let placement = placement_of(database, &runners[1]).await?;
    fleet.pass().await?;
    fleet.cleaned(placement).await?;
    for _ in 0..2 {
        heard(database, SECOND_HOST).await?;
        fleet.pass().await?;
    }
    assert_eq!(
        placed(database, 100).await?,
        1,
        "the run has no runner on a machine"
    );
    fleet.finish().await
}

/// While a run waits, a pool asks a platform for one plain runner at a time:
/// each time the run is placed, all the plain requests behind it are withdrawn.
#[tokio::test]
async fn while_runs_wait_a_pool_asks_a_platform_for_one_plain_runner_at_a_time() -> Result<()> {
    let fleet = fleet(1).await?;
    let database = &fleet.setup.app.database;
    sql(
        database,
        "UPDATE host_resource_domains SET cpu_millis=0;
         UPDATE runner_pools SET min_count=3,desired_count=3 WHERE id='pool-gh'",
    )
    .await?;
    for round in 1..=3 {
        fleet.pass().await?;
        assert_eq!(
            number(
                database,
                "SELECT COUNT(*) FROM runners r JOIN workload_intents i ON i.workload_id=r.id
                  WHERE r.target_run_id=100 AND i.status='queued'"
            )
            .await?,
            1,
            "pass {round}: the setup, the run waits for a machine"
        );
        let plain = plain_requests(database).await?;
        assert!(plain <= 1, "pass {round}: {plain} plain requests wait");
    }
    fleet.finish().await
}

/// The eviction's read asks which machines still have a place coming back. It
/// finds those placements through the partial indexes of migration 0059 and
/// walks neither a pool's runners of the past nor every placement.
#[tokio::test]
async fn the_eviction_reads_live_placements_and_walks_no_pools_history() -> Result<()> {
    let setup = setup("").await?;
    let database = &setup.app.database;
    sql(
        database,
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<5000)
         INSERT INTO runners (id,pool_id,name,status,busy,created_at,updated_at,deleted_at)
           SELECT 'gone-'||i,'pool-linux','gone-'||i,'deleted',0,i,i,i FROM n;
         ANALYZE;",
    )
    .await?;
    for statement in [
        IDLE_FLEET_RUNNERS,
        CLAIM_IDLE_FLEET_RUNNER,
        IDLE_OTHER_FLEET_RUNNER,
        REQUESTS_WITH_A_PLACE_COMING,
        PLACES_COMING_BACK,
    ] {
        let steps: Vec<String> = sqlx::query(sqlx::AssertSqlSafe(format!(
            "EXPLAIN QUERY PLAN {statement}"
        )))
        .fetch_all(database)
        .await?
        .iter()
        .map(|row| row.get("detail"))
        .collect();
        for index in [
            "workload_placements_unsettled_idx",
            "capacity_allocations_held_idx",
        ] {
            assert!(
                steps.iter().any(|step| step.contains(index)),
                "no step reads {index}: {steps:#?}"
            );
        }
        let walks = steps.iter().any(|step| {
            ["r", "gone", "asking"]
                .iter()
                .any(|table| format!("{step} ").starts_with(&format!("SCAN {table} ")))
                || (step.starts_with("SEARCH r ") && step.ends_with("(pool_id=?)"))
        });
        assert!(!walks, "a pool's history is walked: {steps:#?}");
    }
    setup.finish().await
}

/// The older run's start is deferred and the younger one's then fails: the pool
/// still says that it waits for what was deferred.
#[tokio::test]
async fn a_later_start_that_fails_does_not_lose_the_deferral_of_the_same_pass() -> Result<()> {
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
    setup
        .github_registrations
        .conflict
        .store(true, Ordering::SeqCst);
    pass(&setup).await?;
    assert_eq!(
        number(
            database,
            "SELECT COUNT(*) FROM runners WHERE target_run_id=101 AND status='failed'"
        )
        .await?,
        1,
        "the setup: the Docker start failed"
    );
    assert_eq!(
        number(
            database,
            "SELECT COUNT(*) FROM runner_events WHERE pool_id='ci' AND event='Runner provisioning waiting'"
        )
        .await?,
        1,
        "the deferred macOS start left no word"
    );
    setup.finish().await
}

// ---------------------------------------------------------------------------
// A full pool and a full built-in host
// ---------------------------------------------------------------------------

/// Pool `ci` of one place, filled by the warm runner of `provider` it keeps,
/// and able to run Docker and Tart runners. The runner is past every grace
/// period.
async fn full_with_a_warm(provider: &str) -> Result<Setup> {
    let setup = setup(&format!(
        "{} UPDATE runner_pools SET min_count=1,desired_count=1,provider='{provider}',providers='[\"{provider}\"]',tart_image='base' WHERE id='ci';",
        pool("ci", 1, 9),
    ))
    .await?;
    let database = &setup.app.database;
    switch(database, true).await?;
    setup.manager.tart_gate.add_permits(1);
    pass(&setup).await?;
    setup.tart_start_ended().await?;
    pass(&setup).await?;
    assert_eq!(registered(&setup), [None], "the setup: the pool's minimum");
    later(database, PAST_GRACE).await?;
    sql(
        database,
        "UPDATE runner_pools SET providers='[\"docker\",\"tart\"]' WHERE id='ci'",
    )
    .await?;
    Ok(setup)
}

/// The pool's own warm macOS runner holds the Mac's last slot, so admission
/// refuses the run's runner for as long as it stays. It makes way, and the run
/// starts in the same pass.
#[tokio::test]
async fn a_warm_runner_that_holds_the_macs_slot_makes_way_for_the_run() -> Result<()> {
    let setup = full_with_a_warm("tart").await?;
    let database = &setup.app.database;
    let holder: String = sqlx::query_scalar("SELECT container_id FROM runners WHERE pool_id='ci'")
        .fetch_one(database)
        .await?;
    *setup
        .manager
        .slot_held_by
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(holder.clone());
    sql(
        database,
        &format!(
            "{}{}",
            run(100, "pull_request", "topic"),
            job_on(1000, 100, 5, "macos")
        ),
    )
    .await?;
    setup.manager.tart_gate.add_permits(1);
    pass(&setup).await?;
    setup.tart_start_ended().await?;
    assert_eq!(setup.manager.removed(), [holder]);
    assert_eq!(in_service(&setup).await?, BTreeMap::from([(Some(100), 1)]));
    setup.finish().await
}

/// The other way round from the full Mac: the Docker host is full and the warm
/// runner is a macOS one, which would free nothing. It stays, pass after pass
/// writes nothing new, and it goes once the host has room.
#[tokio::test]
async fn a_full_docker_host_costs_no_warm_macos_runner() -> Result<()> {
    let setup = full_with_a_warm("tart").await?;
    let database = &setup.app.database;
    setup.manager.refuse_docker.store(true, Ordering::SeqCst);
    sql(
        database,
        &format!(
            "{}{}",
            run(100, "pull_request", "topic"),
            job_on(1000, 100, 5, "linux")
        ),
    )
    .await?;
    let mut first = None;
    for round in 1..=5 {
        later(database, 3).await?;
        pass(&setup).await?;
        let now = written(database).await?;
        let first = *first.get_or_insert(now);
        assert_eq!(
            now, first,
            "pass {round}: [events, audits, runners, requests]"
        );
        assert!(setup.manager.removed().is_empty(), "pass {round}");
    }
    setup.manager.refuse_docker.store(false, Ordering::SeqCst);
    later(database, 3).await?;
    pass(&setup).await?;
    assert_eq!(in_service(&setup).await?, BTreeMap::from([(Some(100), 1)]));
    setup.finish().await
}

/// The warm runner is on a machine and the run's runner is for the built-in
/// host. The warm runner goes once that host has admitted the run's, but its
/// place is free only when the machine proves it: the admission is given back,
/// the plain runner the pool is short of does not take the place, and the run
/// starts then. The pool's other place is a busy runner of an earlier run.
#[tokio::test]
async fn a_warm_machine_runner_makes_way_for_a_run_on_the_built_in_host() -> Result<()> {
    let (fleet, runners) = warm_fleet(1, 1, 1).await?;
    let database = &fleet.setup.app.database;
    switch(database, true).await?;
    sql(
        database,
        "UPDATE runner_pools SET providers='[\"docker\",\"tart\"]',tart_image='base' WHERE id='pool-gh';
         UPDATE pool_execution_profiles SET placement='machines_first' WHERE pool_id='pool-gh';",
    )
    .await?;
    later(database, 5).await?;
    seen_listening(&fleet.setup).await?;
    sql(
        database,
        &format!(
            "UPDATE runner_pools SET min_count=2,desired_count=2,max_count=2 WHERE id='pool-gh';
             INSERT INTO runners (id,pool_id,name,status,busy,target_run_id,created_at,updated_at)
               VALUES ('at-work','pool-gh','at-work','busy',1,50,unixepoch()*1000,unixepoch()*1000);
             {}{}",
            run(100, "pull_request", "topic"),
            job_on(1000, 100, 1, "macos")
        ),
    )
    .await?;
    let placement = placement_of(database, &runners[0]).await?;
    for _ in 0..2 {
        fleet.pass().await?;
    }
    assert!(removed(database, &runners[0]).await?, "the warm runner");
    assert_eq!(fleet.setup.manager.admissions("tart").len(), 1);
    assert!(
        fleet
            .setup
            .manager
            .other_requests()
            .iter()
            .any(|request| request.starts_with("DELETE /v1/admissions/")),
        "the admission is not held while the place comes back"
    );
    assert_eq!(
        number(database, "SELECT COUNT(*) FROM runners").await?,
        2,
        "nothing is recorded while the place is not free"
    );
    fleet.setup.manager.tart_gate.add_permits(1);
    fleet.cleaned(placement).await?;
    for _ in 0..2 {
        fleet.pass().await?;
        fleet.setup.tart_start_ended().await?;
    }
    assert_eq!(rows_in_service(database, "pool-gh", Some(100)).await?, 1);
    assert_eq!(rows_in_service(database, "pool-gh", None).await?, 0);
    fleet.finish().await
}

/// A plain job older than the run is served first when a place is made for the
/// two of them: a warm Docker runner makes way for the macOS runner it asks
/// for. If the Mac refuses that one, the run gets the place instead.
#[tokio::test]
async fn an_older_plain_job_goes_first_when_a_warm_runner_makes_way() -> Result<()> {
    for mac_full in [false, true] {
        let what = format!("every slot of the Mac taken: {mac_full}");
        let setup = setup(&format!(
            "{} UPDATE runner_pools SET min_count=1,desired_count=1 WHERE id='ci';",
            two_provider_pool("ci", 2, 9),
        ))
        .await?;
        let database = &setup.app.database;
        switch(database, true).await?;
        pass(&setup).await?;
        assert_eq!(setup.manager.starts("docker").len(), 1, "{what}: the setup");
        later(database, PAST_GRACE).await?;
        setup.manager.refuse_tart.store(mac_full, Ordering::SeqCst);
        // The pool's other place is a busy runner of an earlier run.
        sql(
            database,
            &format!(
                "INSERT INTO runners (id,pool_id,name,status,busy,target_run_id,created_at,updated_at)
                   VALUES ('at-work','ci','at-work','busy',1,50,unixepoch()*1000,unixepoch()*1000);
                 {}{}{}{}",
                run(200, "pull_request", "topic"),
                job(2000, 200, 8, &format!("{LABEL}\",\"macos")),
                run(100, "pull_request", "topic"),
                job_on(1000, 100, 1, "linux"),
            ),
        )
        .await?;
        setup.manager.tart_gate.add_permits(1);
        pass(&setup).await?;
        setup.tart_start_ended().await?;
        let started = (
            setup.manager.starts("tart").len(),
            rows_in_service(database, "ci", Some(100)).await?,
        );
        assert_eq!(
            started,
            if mac_full { (0, 1) } else { (1, 0) },
            "{what}: (macOS runners started for the plain job, runners for the run)"
        );
        assert_eq!(
            setup.manager.removed().len(),
            1,
            "{what}: warm runners gone"
        );
        setup.finish().await?;
    }
    Ok(())
}

/// One place is stuck and the other busy, so the run waits for the busy one. A
/// macOS run that can't start, every slot of the Mac taken, has no place kept:
/// the younger plain Linux job takes the one a plain start still has. With a
/// slot free the place is the run's.
#[tokio::test]
async fn a_run_for_a_full_mac_holds_back_no_younger_plain_job() -> Result<()> {
    for mac_full in [false, true] {
        let what = format!("every slot of the Mac taken: {mac_full}");
        let (fleet, runners) = warm_fleet(2, 2, 2).await?;
        let database = &fleet.setup.app.database;
        switch(database, true).await?;
        stuck(database, &runners[0]).await?;
        fleet
            .setup
            .manager
            .refuse_tart
            .store(mac_full, Ordering::SeqCst);
        sql(
            database,
            &format!(
                "UPDATE runners SET status='busy',busy=1 WHERE id='{}';
                 UPDATE runner_pools SET min_count=0,providers='[\"docker\",\"tart\"]',tart_image='base' WHERE id='pool-gh';
                 UPDATE pool_execution_profiles SET placement='machines_first' WHERE pool_id='pool-gh';
                 {}{}{}{}",
                runners[1],
                run(100, "pull_request", "topic"),
                job_on(1000, 100, 5, "macos"),
                run(200, "pull_request", "topic"),
                job(2000, 200, 1, LABEL),
            ),
        )
        .await?;
        for _ in 0..3 {
            fleet.pass().await?;
        }
        assert_eq!(
            rows_in_service(database, "pool-gh", None).await?,
            1 + i64::from(mac_full),
            "{what}: the busy runner, and one for the plain job"
        );
        fleet.finish().await?;
    }
    Ok(())
}

/// The pool has two places, one busy and one held by a warm macOS runner of the
/// built-in Mac. A plain Linux job has waited for eight minutes and a macOS run
/// for one. The plain job goes to a machine: at once, or after the built-in
/// Docker host refused it. It is the older one, so it gets the place the warm
/// runner leaves, and the run waits.
#[tokio::test]
async fn an_older_plain_job_that_goes_to_a_machine_is_served_before_a_younger_run() -> Result<()> {
    let mut wrong = Vec::new();
    for placement in ["machines_first", "host_first"] {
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
        setup.manager.tart_gate.add_permits(2);
        fleet.pass().await?;
        setup.tart_start_ended().await?;
        fleet.pass().await?;
        cancel(database, 3000).await?;
        assert_eq!(setup.manager.starts("tart").len(), 1, "the setup");
        later(database, PAST_GRACE).await?;
        sql(
            database,
            &format!(
                "UPDATE pool_execution_profiles SET enabled=1 WHERE pool_id='pool-gh';
                 UPDATE runner_pools SET min_count=2,desired_count=2 WHERE id='pool-gh';
                 INSERT INTO runners (id,pool_id,name,status,busy,target_run_id,created_at,updated_at)
                   VALUES ('at-work','pool-gh','at-work','busy',1,50,unixepoch()*1000,unixepoch()*1000);
                 {}{}{}{}",
                run(200, "pull_request", "topic"),
                job(2000, 200, 8, &format!("{LABEL}\",\"linux")),
                run(100, "pull_request", "topic"),
                job_on(1000, 100, 1, "macos"),
            ),
        )
        .await?;
        setup
            .manager
            .refuse_docker
            .store(placement == "host_first", Ordering::SeqCst);
        for _ in 0..3 {
            fleet.pass().await?;
            setup.tart_start_ended().await?;
        }
        let served = (
            number(
                database,
                "SELECT COUNT(*) FROM runners r JOIN workload_placements p ON p.workload_id=r.id
                  WHERE r.pool_id='pool-gh' AND r.target_run_id IS NULL AND r.deleted_at IS NULL",
            )
            .await?,
            rows_in_service(database, "pool-gh", Some(100)).await?,
        );
        if served != (1, 0) {
            wrong.push(format!(
                "{placement}: (plain runners on the machine, runners for the run) is {served:?}"
            ));
        }
        assert_eq!(
            setup.manager.removed().len(),
            1,
            "{placement}: warm runners gone"
        );
        fleet.finish().await?;
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    Ok(())
}

/// A full `pool-gh` of two places, with a machine for Linux (`placement`) and
/// the built-in host (`providers`): one place is a busy runner of an earlier run,
/// the other the warm macOS runner the pool keeps on the built-in Mac, past every
/// grace period. A plain Linux job has waited eight minutes, a macOS run one.
async fn full_with_an_older_plain_job(placement: &str, providers: &str) -> Result<Fleet> {
    let (fleet, _) = warm_fleet(0, 2, 0).await?;
    let database = &fleet.setup.app.database;
    switch(database, true).await?;
    // With no platform on the machine yet, the warm runner starts on the Mac.
    sql(
        database,
        &format!(
            "UPDATE runner_pools SET providers='{providers}',tart_image='base' WHERE id='pool-gh';
             UPDATE pool_execution_profiles SET enabled=0,placement='{placement}' WHERE pool_id='pool-gh';
             {}{}",
            run(300, "pull_request", "topic"),
            job(3000, 300, 1, &format!("{LABEL}\",\"macos")),
        ),
    )
    .await?;
    fleet.setup.manager.tart_gate.add_permits(1);
    fleet.pass().await?;
    fleet.setup.tart_start_ended().await?;
    assert_eq!(
        rows_in_service(database, "pool-gh", None).await?,
        1,
        "the setup: the warm macOS runner"
    );
    cancel(database, 3000).await?;
    later(database, PAST_GRACE).await?;
    sql(
        database,
        &format!(
            "UPDATE pool_execution_profiles SET enabled=1 WHERE pool_id='pool-gh';
             UPDATE runner_pools SET min_count=2,desired_count=2 WHERE id='pool-gh';
             INSERT INTO runners (id,pool_id,name,status,busy,target_run_id,created_at,updated_at)
               VALUES ('at-work','pool-gh','at-work','busy',1,50,unixepoch()*1000,unixepoch()*1000);
             {}{}{}{}",
            run(200, "pull_request", "topic"),
            job(2000, 200, 8, &format!("{LABEL}\",\"linux")),
            run(100, "pull_request", "topic"),
            job_on(1000, 100, 1, "macos"),
        ),
    )
    .await?;
    Ok(fleet)
}

/// The warm runner makes way for an older plain job too when that job's runner
/// goes to a machine, and the younger run does not get the place instead. Where
/// the job can't start, its machine full or silent and the built-in host without
/// Docker, the run gets it.
#[tokio::test]
async fn an_older_plain_job_for_a_machine_goes_before_a_younger_run() -> Result<()> {
    const BOTH: &str = r#"["docker","tart"]"#;
    const NO_DOCKER: &str = r#"["tart"]"#;
    // What the plain job and the run get: (the plain job's runners on the
    // machine, its runners on the built-in host, the run's runners).
    let cases = [
        ("machines_first", BOTH, "room", (1, 0, 0)),
        ("machines_first", NO_DOCKER, "room", (1, 0, 0)),
        ("host_first", BOTH, "Docker full", (1, 0, 0)),
        ("machines_first", BOTH, "machine full", (0, 1, 0)),
        ("machines_first", NO_DOCKER, "machine full", (0, 0, 1)),
        ("machines_first", NO_DOCKER, "machine silent", (0, 0, 1)),
    ];
    let mut wrong = Vec::new();
    for (placement, providers, state, expected) in cases {
        let what = format!("{placement}, built-in host {providers}, {state}");
        let fleet = full_with_an_older_plain_job(placement, providers).await?;
        let database = &fleet.setup.app.database;
        match state {
            "Docker full" => fleet
                .setup
                .manager
                .refuse_docker
                .store(true, Ordering::SeqCst),
            "machine full" => {
                sql(database, "UPDATE host_resource_domains SET cpu_millis=0").await?;
            }
            _ => {}
        }
        for _ in 0..3 {
            fleet.setup.manager.tart_gate.add_permits(1);
            if state == "machine silent" {
                last_heard(database, HOST, 11).await?;
                pass(&fleet.setup).await?;
            } else {
                fleet.pass().await?;
            }
            fleet.setup.tart_start_ended().await?;
        }
        let got = (
            number(
                database,
                "SELECT COUNT(*) FROM runners r JOIN workload_placements p ON p.workload_id=r.id
                  WHERE r.target_run_id IS NULL AND r.deleted_at IS NULL",
            )
            .await?,
            i64::try_from(fleet.setup.manager.starts("docker").len())?,
            rows_in_service(database, "pool-gh", Some(100)).await?,
        );
        let gone = fleet.setup.manager.removed().len();
        if got != expected || gone != 1 {
            wrong.push(format!(
                "{what}: got {got:?}, expected {expected:?}; {gone} warm runners gone"
            ));
        }
        fleet.finish().await?;
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    Ok(())
}

// ---------------------------------------------------------------------------
// Which pool serves the run, and what a waiting run leaves to others
// ---------------------------------------------------------------------------

/// A paused machine can't clean up its idle plain runner, and only that would
/// free the pool's one place for a run: the run goes to another pool for its
/// label, though this pool has a second machine to start on. With the first
/// machine up it stays, and the warm runner makes way.
#[tokio::test]
async fn a_run_leaves_a_pool_whose_only_place_is_on_a_paused_machine() -> Result<()> {
    for paused in [false, true] {
        let fleet = one_place(true).await?;
        let database = &fleet.setup.app.database;
        fleet.running().await?;
        add_a_way_out(database).await?;
        sql(
            database,
            "UPDATE runner_pools SET min_count=0 WHERE id='pool-gh'",
        )
        .await?;
        later(database, 5).await?;
        seen_listening(&fleet.setup).await?;
        another_run(database, 100, 1).await?;
        heard(database, HOST).await?;
        if paused {
            sql(
                database,
                &format!(
                    "UPDATE fleet_hosts SET lifecycle_state='paused',authority_expires_at=NULL WHERE id='{HOST}'"
                ),
            )
            .await?;
        }
        heard(database, SECOND_HOST).await?;
        pass(&fleet.setup).await?;
        assert_eq!(
            rows_in_service(database, "ci", Some(100)).await?,
            i64::from(paused),
            "paused: {paused}: the other pool's runners for the run"
        );
        fleet.finish().await?;
    }
    Ok(())
}

/// While a run waits, the one plain request a platform has stops no plain job
/// of the pool's other platform.
#[tokio::test]
async fn a_waiting_plain_request_stops_no_other_platform() -> Result<()> {
    let fleet = fleet(1).await?;
    let database = &fleet.setup.app.database;
    add_platform(database, true, 0).await?;
    sql(
        database,
        &format!(
            "UPDATE host_resource_domains SET cpu_millis=0;
             UPDATE runner_pools SET providers='[\"docker\",\"tart\"]',tart_image='base' WHERE id='pool-gh';
             UPDATE workflow_jobs SET created_at=created_at-{} WHERE run_id=100;
             {}{}{}{}",
            5 * MINUTE,
            run(200, "pull_request", "topic"),
            job(2000, 200, 3, &format!("{LABEL}\",\"linux")),
            job(2001, 200, 3, &format!("{LABEL}\",\"linux")),
            job(2002, 200, 1, &format!("{LABEL}\",\"macos")),
        ),
    )
    .await?;
    for _ in 0..3 {
        heard(database, SECOND_HOST).await?;
        fleet.pass().await?;
    }
    let asked: Vec<(String, i64)> = sqlx::query_as(
        "SELECT profile.execution_os,COUNT(*) FROM workload_intents request
           JOIN runners asking ON asking.id=request.workload_id
           JOIN pool_execution_profiles profile ON profile.id=request.profile_id
          WHERE request.status='queued' AND asking.target_run_id IS NULL
          GROUP BY profile.execution_os ORDER BY profile.execution_os",
    )
    .fetch_all(database)
    .await?;
    assert_eq!(
        asked,
        [("linux".to_owned(), 1), ("macos".to_owned(), 1)],
        "plain requests waiting, by platform"
    );
    fleet.finish().await
}

/// A run that waits for the busy runner of a full pool asks the host for nothing
/// and writes nothing new, pass after pass, with younger plain jobs waiting
/// behind it.
#[tokio::test]
async fn a_run_that_waits_in_a_full_pool_writes_nothing_new() -> Result<()> {
    let setup = setup(&format!(
        "{} INSERT INTO runners (id,pool_id,name,status,busy,created_at,updated_at)
              VALUES ('taken','ci','taken','busy',1,unixepoch()*1000,unixepoch()*1000);
         {}{}{}{}",
        pool("ci", 1, 9),
        waiting_run(100, 1, 5),
        run(200, "pull_request", "topic"),
        job(2000, 200, 1, LABEL),
        job(2001, 200, 1, LABEL),
    ))
    .await?;
    let database = &setup.app.database;
    switch(database, true).await?;
    let mut first = None;
    for round in 1..=6 {
        pass(&setup).await?;
        later(database, 1).await?;
        let now = written(database).await?;
        let first = *first.get_or_insert(now);
        assert_eq!(
            now, first,
            "pass {round}: [events, audits, runners, requests]"
        );
    }
    assert!(setup.manager.admissions("docker").is_empty());
    assert!(registered(&setup).is_empty());
    setup.finish().await
}

/// The older run's start is deferred and the younger one's then fails in a way
/// that counts against no one, its row refused by the database: the pool still
/// says that it waits for what was deferred.
#[tokio::test]
async fn an_uncounted_later_error_does_not_lose_the_deferral_of_the_same_pass() -> Result<()> {
    let setup = setup(&format!(
        "{}{}{}{}{}
         CREATE TRIGGER no_row_for_101 BEFORE INSERT ON runners WHEN NEW.target_run_id=101
           BEGIN SELECT RAISE(ABORT,'no row'); END;",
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
    pass(&setup).await?;
    assert_eq!(
        number(
            database,
            "SELECT provision_failure_count FROM runner_pools WHERE id='ci'"
        )
        .await?,
        0,
        "the setup: the error is not a counted failure"
    );
    assert_eq!(
        number(
            database,
            "SELECT COUNT(*) FROM runner_events WHERE pool_id='ci' AND event='Pool reconciliation failed'"
        )
        .await?,
        1,
        "the setup: the pass ended on the error"
    );
    assert_eq!(
        number(
            database,
            "SELECT COUNT(*) FROM runner_events WHERE pool_id='ci' AND event='Runner provisioning waiting'"
        )
        .await?,
        1,
        "the deferred macOS start left no word"
    );
    setup.finish().await
}
