//! A finished runner's slot is refilled within seconds, not after one to
//! three 30-second waits (#410).
//!
//! `fleet::end_tick` is one tick of the end worker `main` spawns beside
//! `start_worker`. It takes the time it runs at, so the tests step it at
//! modelled times (the runner's job ends at 0, a tick at 1 s, 2 s, ...)
//! without waiting. The machine is the stand-in of
//! `gitlab_lifecycle_tests::Fleet` on a real database file; the tests play its
//! agent, and the webhook is what the API's `workflow_job` handler writes
//! (`gridops_core::associate_runner_with_job`).
//!
//! What the worker must never do is as much the subject as what it does:
//! capacity is released only by the agent's `Cleaned` result, and a webhook
//! that is wrong, late or repeated changes the time and nothing else.

use super::*;
use gitlab_lifecycle_tests::Fleet;
use gridops_core::fleet::{
    PlacementId,
    protocol::outcomes::{CommandOutcome, DiagnosticCode, FailureCode, SuccessEvidence},
};

const REPOSITORY: &str = "INSERT INTO repositories (id,installation_id,owner,name,full_name,private,default_branch,html_url,last_synced_at,created_at,updated_at)
      VALUES (10,1,'octo-org','app','octo-org/app',0,'main','https://github.com/octo-org/app',1,1,1);";

fn database(fleet: &Fleet) -> &SqlitePool {
    &fleet.setup.app.database
}

/// `pool-gh` with a repository to hang jobs on.
async fn github_fleet() -> Result<Fleet> {
    let fleet = Fleet::github().await?;
    sqlx::raw_sql(REPOSITORY).execute(database(&fleet)).await?;
    Ok(fleet)
}

/// One event of `job` as the API's `workflow_job` handler records it for the
/// runner: `in_progress` marks it busy, `completed` marks it online again with
/// the job as its last.
async fn job_event(fleet: &Fleet, runner: &str, job: i64, status: &str) -> Result<()> {
    let database = database(fleet);
    let name: String = sqlx::query_scalar("SELECT name FROM runners WHERE id=?")
        .bind(runner)
        .fetch_one(database)
        .await?;
    let now = now_millis();
    sqlx::query(
        "INSERT OR IGNORE INTO workflow_runs (id,repository_id,workflow_name,run_number,event,status,head_branch,head_sha,html_url,github_created_at,github_updated_at,created_at,updated_at)
           VALUES (900,10,'CI',1,'push','in_progress','main','abc','https://github.com/octo-org/app/actions/runs/900',?1,?1,?1,?1)",
    )
    .bind(now)
    .execute(database)
    .await?;
    sqlx::query(
        "INSERT OR IGNORE INTO workflow_jobs (id,run_id,name,status,labels,html_url,created_at,updated_at)
           VALUES (?1,900,'job','in_progress','[]','https://github.com/octo-org/app/actions/runs/900/job/1',?2,?2)",
    )
    .bind(job)
    .bind(now)
    .execute(database)
    .await?;
    gridops_core::associate_runner_with_job(
        database,
        job,
        status,
        Some(7_000 + job),
        Some(&name),
        now,
    )
    .await?;
    Ok(())
}

/// The runner's job ran and ended.
async fn job_ended(fleet: &Fleet, runner: &str, job: i64) -> Result<()> {
    job_event(fleet, runner, job, "in_progress").await?;
    job_event(fleet, runner, job, "completed").await
}

/// The agent's answer to the placement's newest inspect: the runner is there.
async fn still_there(fleet: &Fleet, placement: PlacementId) -> Result<()> {
    fleet
        .answer(
            placement,
            "inspect",
            CommandOutcome::Succeeded {
                evidence: Box::new(SuccessEvidence::Inspected {
                    local_identity: Some(Fleet::container()?),
                }),
            },
        )
        .await
}

/// The agent's answer to the placement's newest inspect: the runner is gone.
async fn gone(fleet: &Fleet, placement: PlacementId) -> Result<()> {
    fleet
        .failed(placement, "inspect", FailureCode::ResourceUnavailable, None)
        .await
}

async fn tick(fleet: &Fleet, now: i64) -> Result<()> {
    fleet::end_tick(&fleet.setup.app, now).await
}

async fn passes(fleet: &Fleet) -> Result<i64> {
    Ok(sqlx::query_scalar("SELECT COUNT(*) FROM reconciler_passes")
        .fetch_one(database(fleet))
        .await?)
}

/// What the placement's capacity is: `committed` while held, `released`
/// after the agent's `Cleaned` result.
async fn capacity(fleet: &Fleet, placement: PlacementId) -> Result<String> {
    Ok(sqlx::query_scalar(
        "SELECT COALESCE(group_concat(DISTINCT state),'none') FROM capacity_allocations WHERE placement_id=?",
    )
    .bind(placement.to_string())
    .fetch_one(database(fleet))
    .await?)
}

/// The statuses of the pool's intents, oldest first.
async fn intents(fleet: &Fleet) -> Result<Vec<String>> {
    Ok(sqlx::query_scalar(
        "SELECT status FROM workload_intents WHERE pool_id='pool-gh' ORDER BY created_at,rowid",
    )
    .fetch_all(database(fleet))
    .await?)
}

async fn placements(fleet: &Fleet) -> Result<i64> {
    Ok(sqlx::query_scalar(
        "SELECT COUNT(*) FROM workload_placements p JOIN workload_intents i ON i.id=p.intent_id WHERE i.pool_id='pool-gh'",
    )
    .fetch_one(database(fleet))
    .await?)
}

/// A pool of two with room for one runner and a running one: the second
/// runner's request is queued. The pass's inspect of the first is still
/// open.
async fn full_machine_unanswered() -> Result<(Fleet, String, PlacementId)> {
    let fleet = github_fleet().await?;
    sqlx::query("UPDATE host_resource_domains SET cpu_millis=1500")
        .execute(database(&fleet))
        .await?;
    let (runner, placement) = fleet.running().await?;
    sqlx::query("UPDATE runner_pools SET min_count=2,desired_count=2 WHERE id='pool-gh'")
        .execute(database(&fleet))
        .await?;
    fleet.pass().await?;
    assert_eq!(
        intents(&fleet).await?,
        ["admitted", "queued"],
        "the second runner waits for room"
    );
    Ok((fleet, runner, placement))
}

/// [`full_machine_unanswered`], with the agent's last word on the first
/// runner being that it is still there.
async fn full_machine() -> Result<(Fleet, String, PlacementId)> {
    let (fleet, runner, placement) = full_machine_unanswered().await?;
    still_there(&fleet, placement).await?;
    Ok((fleet, runner, placement))
}

/// The issue's case: the job's end is noticed from the webhook, inspected at
/// once, the runner cleaned the moment the agent says it is gone, and the
/// request that was already queued is placed the moment the agent says
/// `Cleaned`. No pass runs in between.
#[tokio::test]
async fn a_finished_job_leads_to_an_inspect_a_cleanup_and_a_queued_runners_admission_without_a_pass()
-> Result<()> {
    let (fleet, runner, placement) = full_machine().await?;
    let passes_before = passes(&fleet).await?;
    let inspects_before = fleet.commands(placement, "inspect").await?;
    let start = now_millis();

    job_ended(&fleet, &runner, 1).await?;
    tick(&fleet, start + 1_000).await?;
    assert_eq!(
        fleet.commands(placement, "inspect").await?,
        inspects_before + 1,
        "the webhook leads to an inspect at once"
    );
    assert_eq!(fleet.commands(placement, "cleanup").await?, 0);

    gone(&fleet, placement).await?;
    tick(&fleet, start + 2_000).await?;
    assert_eq!(
        fleet.commands(placement, "cleanup").await?,
        1,
        "the agent's word that the runner is gone leads to its cleanup at once"
    );
    assert_eq!(capacity(&fleet, placement).await?, "committed");
    assert_eq!(
        intents(&fleet).await?,
        ["admitted", "queued"],
        "nothing is placed before the agent's Cleaned"
    );
    tick(&fleet, start + 3_000).await?;
    assert_eq!(
        fleet.commands(placement, "cleanup").await?,
        1,
        "one cleanup"
    );

    fleet.cleaned(placement).await?;
    assert_eq!(capacity(&fleet, placement).await?, "released");
    tick(&fleet, start + 4_000).await?;
    assert_eq!(
        intents(&fleet).await?,
        ["admitted", "admitted"],
        "the queued request is placed on the next tick"
    );
    assert_eq!(placements(&fleet).await?, 2);
    assert_eq!(passes(&fleet).await?, passes_before, "no pass ran");
    fleet.finish().await
}

/// A lost webhook costs time and nothing else: with no webhook and no worker
/// the passes still inspect, clean and place, as before (#410's fallback).
#[tokio::test]
async fn without_a_webhook_the_passes_alone_still_clean_the_finished_runner_and_place_the_queued_one()
-> Result<()> {
    let (fleet, _runner, placement) = full_machine_unanswered().await?;
    gone(&fleet, placement).await?;
    fleet.pass().await?;
    assert_eq!(fleet.commands(placement, "cleanup").await?, 1);
    // The pass also asks for the runner that replaces the finished one; both
    // requests wait for room.
    assert_eq!(intents(&fleet).await?, ["admitted", "queued", "queued"]);
    fleet.cleaned(placement).await?;
    fleet.pass().await?;
    assert_eq!(intents(&fleet).await?, ["admitted", "admitted", "queued"]);
    fleet.finish().await
}

/// A worker with no webhook to go on does nothing, a runner that has not
/// ended its job is never cleaned, and a repeated webhook asks the machine
/// once.
#[tokio::test]
async fn a_worker_without_a_webhook_does_nothing_and_repeated_webhooks_ask_the_machine_once()
-> Result<()> {
    let (fleet, runner, placement) = full_machine().await?;
    let inspects = fleet.commands(placement, "inspect").await?;
    let start = now_millis();
    for second in 1..=5 {
        tick(&fleet, start + second * 1_000).await?;
    }
    assert_eq!(
        fleet.commands(placement, "inspect").await?,
        inspects,
        "no webhook, no inspect from the worker"
    );

    for _ in 0..5 {
        job_ended(&fleet, &runner, 1).await?;
    }
    for second in 6..=12 {
        tick(&fleet, start + second * 1_000).await?;
    }
    assert_eq!(
        fleet.commands(placement, "inspect").await?,
        inspects + 1,
        "five webhooks, one open inspect"
    );
    assert_eq!(fleet.commands(placement, "cleanup").await?, 0);
    fleet.finish().await
}

/// A webhook for a runner that is still working (its job's `in_progress`
/// arrived, or the agent still finds it) cleans nothing and releases nothing.
#[tokio::test]
async fn a_webhook_for_a_runner_that_is_still_working_changes_nothing() -> Result<()> {
    let (fleet, runner, placement) = full_machine().await?;
    let start = now_millis();

    // The job ended on GitHub's word, the runner is still there on the
    // agent's: inspected, answered, never cleaned.
    job_ended(&fleet, &runner, 1).await?;
    let mut second = 0;
    while second < 40 {
        second += 1;
        tick(&fleet, start + second * 1_000).await?;
        if fleet.commands(placement, "inspect").await? > 1
            && sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM host_commands WHERE placement_id=? AND kind='inspect' AND state='pending'",
            )
            .bind(placement.to_string())
            .fetch_one(database(&fleet))
            .await?
                == 1
        {
            still_there(&fleet, placement).await?;
        }
    }
    assert_eq!(fleet.commands(placement, "cleanup").await?, 0);
    assert_eq!(capacity(&fleet, placement).await?, "committed");
    assert_eq!(intents(&fleet).await?, ["admitted", "queued"]);
    let status: String = sqlx::query_scalar("SELECT status FROM runners WHERE id=?")
        .bind(&runner)
        .fetch_one(database(&fleet))
        .await?;
    assert_eq!(status, "online", "the runner row is not touched");

    // Its next job starts: it is busy, and no longer asked about.
    job_event(&fleet, &runner, 2, "in_progress").await?;
    let inspects = fleet.commands(placement, "inspect").await?;
    for later in 41..=60 {
        tick(&fleet, start + later * 1_000).await?;
    }
    assert_eq!(fleet.commands(placement, "inspect").await?, inspects);
    fleet.finish().await
}

/// The worker looks at an ephemeral GitHub runner only. A persistent runner,
/// and a runner of another platform with a job that ended, are left to the
/// pass.
#[tokio::test]
async fn a_persistent_runner_and_a_job_of_another_platform_lead_to_no_inspect() -> Result<()> {
    for variant in ["persistent", "another platform"] {
        let (fleet, runner, placement) = full_machine().await?;
        match variant {
            "persistent" => {
                sqlx::query("UPDATE runners SET ephemeral=0 WHERE id=?")
                    .bind(&runner)
                    .execute(database(&fleet))
                    .await?;
                sqlx::query("UPDATE pool_execution_profiles SET mode='persistent'")
                    .execute(database(&fleet))
                    .await?;
            }
            _ => {
                sqlx::query("UPDATE runners SET ci_platform='gitlab' WHERE id=?")
                    .bind(&runner)
                    .execute(database(&fleet))
                    .await?;
            }
        }
        let inspects = fleet.commands(placement, "inspect").await?;
        job_ended(&fleet, &runner, 1).await?;
        let start = now_millis();
        for second in 1..=10 {
            tick(&fleet, start + second * 1_000).await?;
        }
        assert_eq!(
            fleet.commands(placement, "inspect").await?,
            inspects,
            "{variant}"
        );
        assert_eq!(fleet.commands(placement, "cleanup").await?, 0, "{variant}");
        fleet.finish().await?;
    }
    Ok(())
}

/// The worker and a pass meet on one placement the agent reported gone: one
/// cleanup, and the exit counted once (a GitLab runner's refused
/// registration counts one failure for the pool, #139).
#[tokio::test]
async fn the_worker_and_a_pass_at_once_issue_one_cleanup_and_count_the_exit_once() -> Result<()> {
    let fleet = Fleet::new(true).await?;
    let (runner, placement) = fleet.running().await?;
    fleet
        .failed(
            placement,
            "inspect",
            FailureCode::ResourceUnavailable,
            Some(DiagnosticCode::RegistrationRefused),
        )
        .await?;
    let start = now_millis();
    for round in 0..3 {
        let app = &fleet.setup.app;
        let (worker, pass) = tokio::join!(
            fleet::end_tick(app, start + round * 1_000),
            fleet::tick(app)
        );
        worker?;
        pass?;
    }
    assert_eq!(fleet.commands(placement, "cleanup").await?, 1);
    let failures: i64 =
        sqlx::query_scalar("SELECT provision_failure_count FROM runner_pools WHERE id='pool-gl'")
            .fetch_one(database(&fleet))
            .await?;
    assert_eq!(failures, 1, "the exit is counted once");
    let status: String = sqlx::query_scalar("SELECT status FROM runners WHERE id=?")
        .bind(&runner)
        .fetch_one(database(&fleet))
        .await?;
    assert_eq!(status, "failed");
    fleet.finish().await
}

/// Capacity is released by the agent's `Cleaned` and by nothing else: not the
/// webhook, not a failed inspect, not a cleanup that was issued, not a cleanup
/// the agent did not prove.
#[tokio::test]
async fn capacity_is_released_only_by_the_agents_cleaned_result() -> Result<()> {
    let (fleet, runner, placement) = full_machine().await?;
    let start = now_millis();
    job_ended(&fleet, &runner, 1).await?;
    assert_eq!(capacity(&fleet, placement).await?, "committed", "webhook");
    tick(&fleet, start + 1_000).await?;
    gone(&fleet, placement).await?;
    assert_eq!(capacity(&fleet, placement).await?, "committed", "gone");
    tick(&fleet, start + 2_000).await?;
    assert_eq!(fleet.commands(placement, "cleanup").await?, 1);
    for second in 3..=10 {
        tick(&fleet, start + second * 1_000).await?;
    }
    assert_eq!(capacity(&fleet, placement).await?, "committed", "issued");
    assert_eq!(intents(&fleet).await?, ["admitted", "queued"]);
    assert_eq!(placements(&fleet).await?, 1, "nothing was placed");

    // A cleanup the agent could not do proves nothing.
    fleet
        .failed(placement, "cleanup", FailureCode::ResourceUnavailable, None)
        .await?;
    for second in 11..=14 {
        tick(&fleet, start + second * 1_000).await?;
    }
    assert_eq!(capacity(&fleet, placement).await?, "committed", "failed");
    assert_eq!(intents(&fleet).await?, ["admitted", "queued"]);
    fleet.finish().await
}

/// A machine that never answers is asked a bounded number of times, a gap
/// apart, and then only by the pass: no pile of commands grows.
#[tokio::test]
async fn a_silent_machine_is_asked_at_most_the_cap_of_times_and_then_left_to_the_pass() -> Result<()>
{
    let (fleet, runner, placement) = full_machine().await?;
    let inspects = fleet.commands(placement, "inspect").await?;
    let start = now_millis();
    job_ended(&fleet, &runner, 1).await?;
    let mut asked_at = Vec::new();
    let mut seen = inspects;
    for tenth in 1..=800 {
        let at = tenth * 100;
        tick(&fleet, start + at).await?;
        let now_seen = fleet.commands(placement, "inspect").await?;
        if now_seen > seen {
            asked_at.push(at);
            seen = now_seen;
        }
        // The agent never answers: the command expires after its deadline,
        // which is shorter than the whole run.
        sqlx::query("UPDATE host_commands SET state='cancelled' WHERE placement_id=? AND kind='inspect' AND state='pending'")
            .bind(placement.to_string())
            .execute(database(&fleet))
            .await?;
    }
    assert_eq!(
        asked_at.len(),
        usize::try_from(fleet::QUICK_RECHECKS)?,
        "asked {asked_at:?} ms after the job ended"
    );
    for pair in asked_at.windows(2) {
        assert!(
            pair[1] - pair[0] >= fleet::QUICK_RECHECK_GAP_MILLIS,
            "{asked_at:?}"
        );
    }
    assert!(
        asked_at[0] <= 1_000,
        "the first look is at once: {asked_at:?}"
    );
    assert_eq!(fleet.commands(placement, "cleanup").await?, 0);
    fleet.finish().await
}

/// A machine whose work authority has ended is not asked at all, and the
/// refused-command count that every refusal raises stays where it was.
#[tokio::test]
async fn a_machine_without_work_authority_is_not_asked_and_no_refusal_is_counted() -> Result<()> {
    let (fleet, runner, placement) = full_machine().await?;
    let inspects = fleet.commands(placement, "inspect").await?;
    job_ended(&fleet, &runner, 1).await?;
    sqlx::query("UPDATE fleet_hosts SET authority_expires_at=1")
        .execute(database(&fleet))
        .await?;
    let refused = |fleet: &Fleet| {
        let database = database(fleet).clone();
        async move {
            sqlx::query_scalar::<_, i64>("SELECT SUM(refused_command_count) FROM fleet_hosts")
                .fetch_one(&database)
                .await
        }
    };
    let before = refused(&fleet).await?;
    let start = now_millis();
    for second in 1..=30 {
        tick(&fleet, start + second * 1_000).await?;
    }
    assert_eq!(fleet.commands(placement, "inspect").await?, inspects);
    assert_eq!(refused(&fleet).await?, before);
    fleet.finish().await
}

/// A quiet fleet costs reads only: twenty rounds of the worker with nothing
/// to do commit nothing to the database and issue no command (#402).
#[tokio::test]
async fn twenty_quiet_rounds_write_nothing() -> Result<()> {
    let (fleet, _runner, placement) = full_machine().await?;
    let commands: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM host_commands")
        .fetch_one(database(&fleet))
        .await?;
    // `data_version` of a connection that writes nothing changes whenever
    // another connection commits.
    let mut observer = database(&fleet).acquire().await?;
    let version = |row: sqlx::sqlite::SqliteRow| row.get::<i64, _>(0);
    let before = version(
        sqlx::query("PRAGMA data_version")
            .fetch_one(&mut *observer)
            .await?,
    );
    let start = now_millis();
    for round in 1..=20 {
        tick(&fleet, start + round * 1_000).await?;
    }
    let after = version(
        sqlx::query("PRAGMA data_version")
            .fetch_one(&mut *observer)
            .await?,
    );
    assert_eq!(after, before, "something was written");
    drop(observer);
    let after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM host_commands")
        .fetch_one(database(&fleet))
        .await?;
    assert_eq!(after, commands);
    assert_eq!(fleet.commands(placement, "cleanup").await?, 0);
    fleet.finish().await
}
