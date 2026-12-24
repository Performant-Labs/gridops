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
    PlacementId, placement,
    protocol::outcomes::{CommandOutcome, DiagnosticCode, FailureCode, SuccessEvidence},
};

const REPOSITORY: &str = "INSERT INTO repositories (id,installation_id,owner,name,full_name,private,default_branch,html_url,last_synced_at,created_at,updated_at)
      VALUES (10,1,'octo-org','app','octo-org/app',0,'main','https://github.com/octo-org/app',1,1,1);";

fn database(fleet: &Fleet) -> &SqlitePool {
    &fleet.setup.app.database
}

/// `pool-gh` with a repository to hang jobs on.
pub(super) async fn github_fleet() -> Result<Fleet> {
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
pub(super) async fn job_ended(fleet: &Fleet, runner: &str, job: i64) -> Result<()> {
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
pub(super) async fn gone(fleet: &Fleet, placement: PlacementId) -> Result<()> {
    fleet
        .failed(placement, "inspect", FailureCode::ResourceUnavailable, None)
        .await
}

pub(super) async fn tick(fleet: &Fleet, now: i64) -> Result<()> {
    fleet::end_tick(&fleet.setup.app, now).await
}

pub(super) async fn passes(fleet: &Fleet) -> Result<i64> {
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
pub(super) async fn full_machine_unanswered() -> Result<(Fleet, String, PlacementId)> {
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
/// runner being that it is still there. It answers every open inspect: the
/// passes before made two when a half minute of the real clock began between
/// them, and one left open keeps the worker from asking.
async fn full_machine() -> Result<(Fleet, String, PlacementId)> {
    let (fleet, runner, placement) = full_machine_unanswered().await?;
    let open = pending(&fleet, "inspect").await?;
    assert!(!open.is_empty(), "the setup: the machine was asked");
    for (id, _) in open {
        fleet.pin(Some(id));
        still_there(&fleet, placement).await?;
    }
    fleet.pin(None);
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

// ---------------------------------------------------------------------------
// A burst: twelve short jobs end within a few seconds.
// ---------------------------------------------------------------------------

use std::collections::BTreeMap;

/// How the burst's agent works through a machine's queue, one command at a
/// time (#318), and how long each takes, in modelled milliseconds. The
/// prepare is the model's, not a measurement: the real one is a pull and a
/// container create.
const INSPECT_TAKES: i64 = 300;
const CLEANUP_TAKES: i64 = 2_000;
const PREPARE_TAKES: i64 = 5_000;
const START_TAKES: i64 = 1_000;
/// Each job ends this long after the one before.
const SPACING: i64 = 500;
const JOBS: usize = 12;
/// A machine prepares this many runners at a time.
const PREPARE_LIMIT: i64 = 3;
/// The pass's schedule in the model: every 30 s, the first one this long
/// after the first job ends.
const PASS_EVERY: i64 = 30_000;
const PASS_PHASE: i64 = 15_000;
/// The same where no request waits (#426): a freed place then waits some 16 s for
/// the pass at the median, as measured on a real host.
const LATE_PASS_PHASE: i64 = 22_000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    /// Passes only, as before #410.
    Before,
    /// Passes and the end worker.
    After,
    /// Those and the early rounds (#426).
    Early,
}

struct Burst {
    mode: Mode,
    /// Modelled milliseconds at which each job ended and each replacement
    /// came online, both in order.
    ended: Vec<i64>,
    online: Vec<i64>,
    /// Commands the machines were sent during the burst, by machine and kind.
    commands: BTreeMap<String, BTreeMap<String, i64>>,
    /// The most quick inspects open on one machine at any moment.
    peak_quick_open: i64,
    /// Registrations GitHub was asked for during the burst, and starts issued.
    registrations: u64,
    starts: i64,
}

impl Burst {
    /// Per slot: how long it stood empty, the job's end to its replacement.
    fn empty(&self) -> Vec<i64> {
        self.ended
            .iter()
            .zip(&self.online)
            .map(|(ended, online)| online - ended)
            .collect()
    }

    fn median(&self) -> i64 {
        let mut empty = self.empty();
        empty.sort_unstable();
        i64::midpoint(empty[JOBS / 2 - 1], empty[JOBS / 2])
    }

    fn longest(&self) -> i64 {
        self.empty().into_iter().max().unwrap_or_default()
    }

    fn count(&self, kind: &str) -> i64 {
        self.commands
            .values()
            .map(|kinds| kinds.get(kind).copied().unwrap_or_default())
            .sum()
    }

    fn report(&self, machines: u32) -> String {
        format!(
            "{machines} machine(s), {:?}: slot empty median {:.1} s, longest {:.1} s; commands {:?}; peak quick inspects open on one machine {}; registrations {}",
            self.mode,
            self.median() as f64 / 1_000.0,
            self.longest() as f64 / 1_000.0,
            self.commands,
            self.peak_quick_open,
            self.registrations,
        )
    }
}

/// The ids and placements of the commands of `kind` waiting for their machine.
async fn pending(fleet: &Fleet, kind: &str) -> Result<Vec<(String, PlacementId)>> {
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT id,placement_id FROM host_commands WHERE kind=? AND state='pending' ORDER BY cursor",
    )
    .bind(kind)
    .fetch_all(database(fleet))
    .await?;
    rows.into_iter()
        .map(|(id, placement)| Ok((id, placement.parse()?)))
        .collect()
}

/// Twelve runners running on `machines` machines (twelve slots, say four each
/// on three machines) of a pool that keeps `wanted`. With more than twelve the
/// others' requests wait for room, as in a pool whose maximum is above what its
/// machines hold; with twelve none waits.
async fn twelve_running(
    machines: u32,
    wanted: usize,
) -> Result<(Fleet, Vec<(String, PlacementId)>)> {
    let mut fleet = github_fleet().await?;
    let cpu = i64::from(12_000 / machines + 500);
    sqlx::query("UPDATE host_resource_domains SET cpu_millis=?")
        .bind(cpu)
        .execute(database(&fleet))
        .await?;
    for index in 1..machines {
        fleet.add_machine(index, cpu).await?;
    }
    sqlx::query("UPDATE fleet_hosts SET max_pending_prepares=?")
        .bind(PREPARE_LIMIT)
        .execute(database(&fleet))
        .await?;
    sqlx::query(
        "UPDATE runner_pools SET min_count=?1,desired_count=?1,max_count=?1 WHERE id='pool-gh'",
    )
    .bind(i64::try_from(wanted)?)
    .execute(database(&fleet))
    .await?;
    for _ in 0..40 {
        fleet.pass().await?;
        for (id, placement) in pending(&fleet, "prepare_environment").await? {
            fleet.pin(Some(id));
            fleet.prepared(placement).await?;
            fleet.pin(None);
        }
        fleet.pass().await?;
        for (id, placement) in pending(&fleet, "start_runner").await? {
            fleet.pin(Some(id));
            fleet.started(placement).await?;
            fleet.pin(None);
        }
        let running: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM workload_placements WHERE state='running'")
                .fetch_one(database(&fleet))
                .await?;
        if running == i64::try_from(JOBS)? {
            break;
        }
    }
    fleet.pass().await?;
    for (id, placement) in pending(&fleet, "inspect").await? {
        fleet.pin(Some(id));
        still_there(&fleet, placement).await?;
        fleet.pin(None);
    }
    let running: Vec<(String, String)> = sqlx::query_as(
        "SELECT r.id,p.id FROM workload_placements p JOIN runners r ON r.id=p.workload_id
          WHERE p.state='running' ORDER BY p.created_at,p.id",
    )
    .fetch_all(database(&fleet))
    .await?;
    assert_eq!(running.len(), JOBS, "twelve runners are running");
    let running = running
        .into_iter()
        .map(|(runner, placement)| Ok((runner, placement.parse()?)))
        .collect::<Result<Vec<_>>>()?;
    Ok((fleet, running))
}

/// One command a modelled agent is working on.
struct Working {
    id: String,
    placement: PlacementId,
    kind: String,
    done_at: i64,
}

/// Runs the burst: the jobs end at `SPACING` apart, and the machines, the
/// start worker, the passes, the end worker (but in `Before`) and the early rounds
/// (in `Early`) run on their schedules in modelled time, until twelve
/// replacements are online. `wanted` is [`twelve_running`]'s.
///
/// The pass is the real pass. Its inspect key is the time bucket of the real
/// clock, which does not move here, so before each pass the finished inspects
/// are counted and removed: as if the half minute had gone by.
async fn burst(machines: u32, wanted: usize, mode: Mode) -> Result<Burst> {
    let (fleet, running) = twelve_running(machines, wanted).await?;
    let pass_phase = if wanted > JOBS {
        PASS_PHASE
    } else {
        LATE_PASS_PHASE
    };
    // Whether the early round was woken, and when it may run again.
    let (mut woken, mut round_from) = (false, 0);
    let database = database(&fleet);
    let app = &fleet.setup.app;
    let hosts: Vec<String> = sqlx::query_scalar("SELECT id FROM fleet_hosts ORDER BY id")
        .fetch_all(database)
        .await?;
    let first_cursor: i64 = sqlx::query_scalar("SELECT COALESCE(MAX(cursor),0) FROM host_commands")
        .fetch_one(database)
        .await?;
    let real_start = now_millis();
    let registrations_before = fleet
        .setup
        .github_registrations
        .asked
        .load(Ordering::SeqCst);
    let ended_at = (0..JOBS)
        .map(|job| i64::try_from(job).map(|job| job * SPACING))
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let mut ended = [false; JOBS];
    let mut agents: BTreeMap<String, Option<Working>> =
        hosts.iter().map(|host| (host.clone(), None)).collect();
    let mut online = Vec::new();
    let mut set_aside: BTreeMap<String, i64> = BTreeMap::new();
    let mut peak_quick_open = 0;
    let mut t = 0;
    while online.len() < JOBS && t < 400_000 {
        for job in 0..JOBS {
            if !ended[job] && ended_at[job] <= t {
                ended[job] = true;
                job_ended(&fleet, &running[job].0, i64::try_from(job)? + 1).await?;
            }
        }
        // The machines: one command at a time, the earliest deadline first.
        for host in &hosts {
            let slot = agents.get_mut(host).context("an agent")?;
            if let Some(work) = slot.take_if(|work| work.done_at <= t) {
                fleet.pin(Some(work.id.clone()));
                let placement = work.placement;
                match work.kind.as_str() {
                    "inspect" => {
                        let job = running.iter().position(|(_, id)| *id == placement);
                        if job.is_some_and(|job| ended[job] && ended_at[job] <= t) {
                            gone(&fleet, placement).await?;
                        } else {
                            still_there(&fleet, placement).await?;
                        }
                    }
                    "cleanup" => fleet.cleaned(placement).await?,
                    "prepare_environment" => fleet.prepared(placement).await?,
                    "start_runner" => fleet.started(placement).await?,
                    other => bail!("the model has no answer for a {other}"),
                }
                fleet.pin(None);
            }
            if slot.is_none() {
                let next: Option<(String, String, String)> = sqlx::query_as(
                    "SELECT id,placement_id,kind FROM host_commands
                      WHERE host_id=? AND state='pending' ORDER BY deadline_at,cursor LIMIT 1",
                )
                .bind(host)
                .fetch_optional(database)
                .await?;
                if let Some((id, placement, kind)) = next {
                    let takes = match kind.as_str() {
                        "inspect" => INSPECT_TAKES,
                        "cleanup" => CLEANUP_TAKES,
                        "prepare_environment" => PREPARE_TAKES,
                        _ => START_TAKES,
                    };
                    sqlx::query("UPDATE host_commands SET state='delivered' WHERE id=?")
                        .bind(&id)
                        .execute(database)
                        .await?;
                    *slot = Some(Working {
                        id,
                        placement: placement.parse()?,
                        kind,
                        done_at: t + takes,
                    });
                }
            }
        }
        if t % 1_000 == 0 {
            // The machines' agents renew their authority as they do.
            fleet.fresh().await?;
            sqlx::query("UPDATE fleet_hosts SET authority_expires_at=?")
                .bind(real_start + t + 90_000)
                .execute(database)
                .await?;
            fleet::start_prepared(app).await?;
            if mode != Mode::Before {
                fleet::end_tick(app, real_start + t).await?;
            }
            woken |= early_pass_tests::woken(app);
            if mode == Mode::Early && woken && t >= round_from {
                let (logs, _guard) = gitlab_lifecycle_tests::Logs::capture();
                early_pass::round(app).await?;
                let rows: Vec<(String, String, i64)> = sqlx::query_as("SELECT r.status, COALESCE(p.state,(SELECT status||coalesce(reason_code,0) FROM workload_intents i WHERE i.workload_id=r.id),0), COUNT(*) FROM runners r LEFT JOIN workload_placements p ON p.workload_id=r.id GROUP BY 1,2").fetch_all(database).await?;
                eprintln!("DEBUG t={t} {rows:?} {}", logs.text());
                woken = false;
                round_from = t + i64::try_from(early_pass::ROUND_GAP.as_millis())?;
            }
        }
        if t % PASS_EVERY == pass_phase {
            // Counted, then removed: a command's key cannot be changed. An
            // inspect that found its runner gone stays until the placement has
            // its cleanup: the pass has still to read it.
            const SETTLED: &str =
                "kind='inspect' AND state IN ('succeeded','failed','cancelled','uncertain')
                AND NOT (state='failed' AND NOT EXISTS (SELECT 1 FROM host_commands c
                          WHERE c.placement_id=host_commands.placement_id AND c.kind='cleanup'))";
            let finished: Vec<(String, i64)> = sqlx::query_as(
                sqlx::AssertSqlSafe(format!(
                    "SELECT host_id,COUNT(*) FROM host_commands WHERE cursor>? AND {SETTLED} GROUP BY host_id"
                )),
            )
            .bind(first_cursor)
            .fetch_all(database)
            .await?;
            for (host, count) in finished {
                *set_aside.entry(host).or_default() += count;
            }
            for table in ["host_command_results", "host_command_attempts"] {
                sqlx::query(sqlx::AssertSqlSafe(format!(
                    "DELETE FROM {table} WHERE command_id IN
                       (SELECT id FROM host_commands WHERE {SETTLED})"
                )))
                .execute(database)
                .await?;
            }
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "DELETE FROM host_commands WHERE {SETTLED}"
            )))
            .execute(database)
            .await?;
            fleet.pass().await?;
        }
        for host in &hosts {
            let open: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM host_commands WHERE host_id=? AND kind='inspect'
                  AND state IN ('pending','delivered','accepted','running') AND idempotency_key LIKE 'quick-inspect:%'",
            )
            .bind(host)
            .fetch_one(database)
            .await?;
            peak_quick_open = peak_quick_open.max(open);
        }
        let now_online: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM workload_placements WHERE state='running' AND created_at>=?",
        )
        .bind(real_start)
        .fetch_one(database)
        .await?;
        while i64::try_from(online.len())? < now_online {
            online.push(t);
        }
        t += 100;
    }
    if online.len() != JOBS {
        let states: Vec<(String, i64)> =
            sqlx::query_as("SELECT state,COUNT(*) FROM workload_placements GROUP BY state")
                .fetch_all(database)
                .await?;
        let commands: Vec<(String, String, i64)> =
            sqlx::query_as("SELECT kind,state,COUNT(*) FROM host_commands GROUP BY kind,state")
                .fetch_all(database)
                .await?;
        let intents: Vec<(String, i64)> =
            sqlx::query_as("SELECT status,COUNT(*) FROM workload_intents GROUP BY status")
                .fetch_all(database)
                .await?;
        bail!(
            "{mode:?}: {} of {JOBS} slots refilled at {t}; placements {states:?}; commands {commands:?}; intents {intents:?}",
            online.len()
        );
    }
    let mut commands: BTreeMap<String, BTreeMap<String, i64>> = BTreeMap::new();
    let rows: Vec<(String, String, i64)> = sqlx::query_as(
        "SELECT host_id,kind,COUNT(*) FROM host_commands WHERE cursor>? GROUP BY host_id,kind",
    )
    .bind(first_cursor)
    .fetch_all(database)
    .await?;
    for (host, kind, count) in rows {
        let name = hosts
            .iter()
            .position(|id| *id == host)
            .map_or(host, |index| format!("machine-{}", index + 1));
        commands.entry(name).or_default().insert(kind, count);
    }
    for (host, count) in set_aside {
        let name = hosts
            .iter()
            .position(|id| *id == host)
            .map_or(host, |index| format!("machine-{}", index + 1));
        *commands
            .entry(name)
            .or_default()
            .entry("inspect".to_owned())
            .or_default() += count;
    }
    let starts: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM host_commands WHERE cursor>? AND kind='start_runner'",
    )
    .bind(first_cursor)
    .fetch_one(database)
    .await?;
    let burst = Burst {
        mode,
        ended: ended_at,
        online,
        commands,
        peak_quick_open,
        registrations: fleet
            .setup
            .github_registrations
            .asked
            .load(Ordering::SeqCst)
            - registrations_before,
        starts,
    };
    fleet.finish().await?;
    Ok(burst)
}

/// Twelve jobs end within six seconds, on one machine and on three: what the
/// machines are sent, what GitHub is asked, and how long each slot stands
/// empty, before and after (modelled time; the pass and the worker are the
/// real code).
#[tokio::test]
async fn a_burst_of_twelve_endings_is_refilled_sooner_for_a_bounded_number_of_commands()
-> Result<()> {
    for machines in [1, 3] {
        let before = burst(machines, 2 * JOBS, Mode::Before).await?;
        let after = burst(machines, 2 * JOBS, Mode::After).await?;
        eprintln!("{}", before.report(machines));
        eprintln!("{}", after.report(machines));
        eprintln!(
            "{machines} machine(s): the last of the twelve slots stands empty {:.1} s before, {:.1} s after",
            before.longest() as f64 / 1_000.0,
            after.longest() as f64 / 1_000.0
        );
        assert!(
            after.median() + 20_000 <= before.median(),
            "the median slot is empty at least 20 s less: before {}, after {}",
            before.median(),
            after.median()
        );
        assert!(after.longest() <= before.longest());
        // What the machines are sent: one cleanup per ended runner, one
        // prepare and one start per replacement, at most two more inspects
        // for each ended runner than the passes alone send, and no more than
        // two quick looks open on a machine at any moment.
        let jobs = i64::try_from(JOBS)?;
        assert_eq!(after.count("cleanup"), jobs, "{}", after.report(machines));
        assert_eq!(after.count("prepare_environment"), jobs);
        assert_eq!(after.count("start_runner"), jobs);
        assert!(
            after.count("inspect") <= before.count("inspect") + 2 * jobs,
            "{}",
            after.report(machines)
        );
        assert!(after.peak_quick_open <= 2, "{}", after.report(machines));
        // GitHub is asked once for each runner started, nothing more.
        assert_eq!(
            i64::try_from(after.registrations)?,
            after.starts,
            "{}",
            after.report(machines)
        );
    }
    Ok(())
}

/// The same burst in a pool whose requests are all served, so that none waits when
/// a place is freed: the early rounds ask for the replacements within seconds,
/// for the same commands and registrations (#426). One machine alone is at work on
/// the burst until long after the pass, whoever asks; it is no slower.
#[tokio::test]
async fn a_burst_without_a_waiting_request_is_refilled_before_the_next_pass() -> Result<()> {
    for (machines, gain) in [(1, 0), (3, 8_000), (12, 14_000)] {
        let before = burst(machines, JOBS, Mode::After).await?;
        let after = burst(machines, JOBS, Mode::Early).await?;
        for burst in [&before, &after] {
            eprintln!("no request waits, {}", burst.report(machines));
        }
        assert!(
            after.median() + gain <= before.median(),
            "the median slot is empty {gain} ms less: before {}, after {}",
            before.median(),
            after.median()
        );
        assert!(after.longest() <= before.longest());
        for kind in ["cleanup", "prepare_environment", "start_runner"] {
            let jobs = i64::try_from(JOBS)?;
            assert_eq!(
                (before.count(kind), after.count(kind)),
                (jobs, jobs),
                "{kind}"
            );
        }
        assert!(after.count("inspect") <= before.count("inspect"));
        assert_eq!(
            (before.registrations, after.registrations),
            (JOBS as u64, JOBS as u64)
        );
    }
    Ok(())
}

/// The pass and the worker share one claim on a placement's end: while one
/// holds it the other leaves the placement, and nothing is lost once it is
/// given back (the pass or the next tick does it).
#[tokio::test]
async fn a_placement_whose_end_is_claimed_is_left_to_the_claimant_and_done_once_it_is_released()
-> Result<()> {
    let (fleet, _runner, placement) = full_machine_unanswered().await?;
    gone(&fleet, placement).await?;
    let record = placement::placements(database(&fleet), &["running"])
        .await?
        .into_iter()
        .find(|candidate| candidate.id == placement)
        .context("the running placement")?;
    let claim = fleet::EndClaim::take(&record).context("the claim")?;
    assert!(fleet::EndClaim::take(&record).is_none(), "one claimant");
    let start = now_millis();
    tick(&fleet, start + 1_000).await?;
    fleet.pass().await?;
    assert_eq!(
        fleet.commands(placement, "cleanup").await?,
        0,
        "neither the worker nor the pass acts while the claim is held"
    );
    drop(claim);
    tick(&fleet, start + 2_000).await?;
    assert_eq!(fleet.commands(placement, "cleanup").await?, 1);
    fleet.finish().await
}

/// A cleaned placement the pass finishes first (inside the worker's second)
/// still has the request that waited for its room placed in that pass.
#[tokio::test]
async fn a_pass_that_finishes_a_cleaned_placement_places_the_request_that_waited_for_it()
-> Result<()> {
    let (fleet, _runner, placement) = full_machine_unanswered().await?;
    gone(&fleet, placement).await?;
    fleet.pass().await?;
    fleet.cleaned(placement).await?;
    assert_eq!(intents(&fleet).await?, ["admitted", "queued", "queued"]);
    // One pass: the finish loop is after its first admission, so this is the
    // pass's own, not the next one's.
    fleet.pass().await?;
    assert_eq!(
        intents(&fleet).await?,
        ["admitted", "admitted", "queued"],
        "placed in the pass that finished the placement"
    );
    fleet.finish().await
}

/// A finish that keeps failing is tried a bounded number of times, then left to
/// the pass: not every second on a slow database (PR-Agent's finding on #425).
#[tokio::test]
async fn a_finish_that_keeps_failing_is_tried_three_times_and_then_left_to_the_pass() -> Result<()>
{
    let (fleet, runner, placement) = full_machine().await?;
    let start = now_millis();
    job_ended(&fleet, &runner, 1).await?;
    tick(&fleet, start + 1_000).await?;
    gone(&fleet, placement).await?;
    tick(&fleet, start + 2_000).await?;
    // The cleanup is proven, and the row comes back into service, so its
    // finish retires it again, which fails; each try is logged by the trigger,
    // which `RAISE(FAIL)` keeps.
    sqlx::raw_sql(
        "CREATE TABLE finish_tries (n INTEGER);
         CREATE TRIGGER finish_fails BEFORE UPDATE OF status ON runners
         WHEN NEW.status='failed'
         BEGIN INSERT INTO finish_tries VALUES (1); SELECT RAISE(FAIL,'the finish fails'); END;",
    )
    .execute(database(&fleet))
    .await?;
    fleet.cleaned(placement).await?;
    sqlx::query("UPDATE runners SET status='online' WHERE id=?")
        .bind(&runner)
        .execute(database(&fleet))
        .await?;
    for second in 3..=200 {
        tick(&fleet, start + second * 1_000).await?;
    }
    let tries: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM finish_tries")
        .fetch_one(database(&fleet))
        .await?;
    assert_eq!(
        tries,
        i64::from(fleet::WORKER_ATTEMPTS),
        "three tries in 200 s, not one a second"
    );
    fleet.finish().await
}

// ---------------------------------------------------------------------------
// #410's end worker and #421's check that withholds a cleanup while an open
// job names the runner.
// ---------------------------------------------------------------------------

/// A second job, open, that GitHub has given to the runner by name: the one
/// `issue_command` looks for before it cleans (#421).
async fn open_job_names(fleet: &Fleet, runner: &str, job: i64) -> Result<()> {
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
        "INSERT INTO workflow_jobs (id,run_id,name,status,runner_name,labels,html_url,created_at,updated_at)
         VALUES (?1,900,'next','in_progress',?2,'[]','https://github.com/octo-org/app/actions/runs/900/job/2',?3,?3)",
    )
    .bind(job)
    .bind(name)
    .bind(now)
    .execute(database)
    .await?;
    Ok(())
}

/// The machine's agent keeps its work authority current, as it does, at the
/// modelled time `now`.
async fn renew(fleet: &Fleet, now: i64) -> Result<()> {
    sqlx::query("UPDATE fleet_hosts SET authority_expires_at=?")
        .bind(now + 90_000)
        .execute(database(fleet))
        .await?;
    Ok(())
}

async fn close_job(fleet: &Fleet, job: i64) -> Result<()> {
    sqlx::query("UPDATE workflow_jobs SET status='completed',conclusion='success' WHERE id=?")
        .bind(job)
        .execute(database(fleet))
        .await?;
    Ok(())
}

async fn refused(fleet: &Fleet) -> Result<i64> {
    Ok(
        sqlx::query_scalar("SELECT SUM(refused_command_count) FROM fleet_hosts")
            .fetch_one(database(fleet))
            .await?,
    )
}

async fn running_placement(fleet: &Fleet, id: PlacementId) -> Result<placement::Placement> {
    placement::placements(database(fleet), &["running"])
        .await?
        .into_iter()
        .find(|candidate| candidate.id == id)
        .context("the running placement")
}

/// The end worker is about to clean a runner on the agent's word that it is
/// gone, and in that moment the agent's newest word is that it is still there,
/// with a job that names it open: `issue_command` withholds the cleanup. Then
/// the worker issues none, releases nothing, reports no fault (no refusal
/// counted, nothing logged at warning), does not spend its tries on it and does
/// not ask again until the agent says "gone" again; when the job ends it
/// cleans the runner.
#[tokio::test]
async fn the_worker_issues_no_cleanup_while_a_job_names_the_runner_and_cleans_once_it_ends()
-> Result<()> {
    let (fleet, runner, placement_id) = full_machine().await?;
    open_job_names(&fleet, &runner, 2).await?;
    let record = running_placement(&fleet, placement_id).await?;
    let identity = Fleet::container()?;
    let (logs, _guard) = gitlab_lifecycle_tests::Logs::capture();
    let before = refused(&fleet).await?;

    // The cleanup branch itself, as the worker calls it, withheld.
    let answer = fleet::end_and_clean(&fleet.setup.app, &record, identity, false, true).await?;
    assert_eq!(answer, placement::IssuedCommand::Withheld);
    assert_eq!(fleet.commands(placement_id, "cleanup").await?, 0);
    assert_eq!(capacity(&fleet, placement_id).await?, "committed");
    assert_eq!(refused(&fleet).await?, before, "no refusal is counted");
    assert!(!logs.text().contains("WARN"), "{}", logs.text());

    // The worker itself, for minutes: the newest word is "still there", so the
    // placement is not read, and nothing is asked of the machine in a loop.
    let commands: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM host_commands")
        .fetch_one(database(&fleet))
        .await?;
    let start = now_millis();
    for second in 1..=300 {
        renew(&fleet, start + second * 1_000).await?;
        tick(&fleet, start + second * 1_000).await?;
    }
    assert_eq!(fleet.commands(placement_id, "cleanup").await?, 0);
    assert_eq!(capacity(&fleet, placement_id).await?, "committed");
    let after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM host_commands")
        .fetch_one(database(&fleet))
        .await?;
    assert!(
        after - commands <= i64::from(fleet::QUICK_RECHECKS),
        "{} commands in 300 s with nothing to do",
        after - commands
    );
    assert!(!logs.text().contains("WARN"), "{}", logs.text());

    // The job ends: the webhook says so, the next look finds the runner gone,
    // and the worker cleans it at once.
    close_job(&fleet, 2).await?;
    job_ended(&fleet, &runner, 3).await?;
    let later = start + 400_000;
    renew(&fleet, later).await?;
    tick(&fleet, later).await?;
    sqlx::query("UPDATE host_commands SET state='cancelled' WHERE placement_id=? AND kind='inspect' AND state='pending' AND cursor<(SELECT MAX(cursor) FROM host_commands WHERE placement_id=? AND kind='inspect')")
        .bind(placement_id.to_string())
        .bind(placement_id.to_string())
        .execute(database(&fleet))
        .await?;
    gone(&fleet, placement_id).await?;
    tick(&fleet, later + 1_000).await?;
    assert_eq!(
        fleet.commands(placement_id, "cleanup").await?,
        1,
        "cleaned once the job has ended"
    );
    fleet.finish().await
}

/// A runner whose last inspect reported it gone is cleaned at once although an
/// open job names it (its `completed` event may be late or lost): nothing is
/// left to kill, so #421 does not withhold it (and a plain pool's place is not
/// held for it).
#[tokio::test]
async fn a_runner_the_agent_reported_gone_is_cleaned_at_once_although_a_job_names_it() -> Result<()>
{
    let (fleet, runner, placement_id) = full_machine().await?;
    job_ended(&fleet, &runner, 1).await?;
    open_job_names(&fleet, &runner, 2).await?;
    let start = now_millis();
    tick(&fleet, start + 1_000).await?;
    gone(&fleet, placement_id).await?;
    tick(&fleet, start + 2_000).await?;
    let seen: Vec<(String, String)> =
        sqlx::query_as("SELECT kind,state FROM host_commands WHERE placement_id=? ORDER BY cursor")
            .bind(placement_id.to_string())
            .fetch_all(database(&fleet))
            .await?;
    assert_eq!(
        fleet.commands(placement_id, "cleanup").await?,
        1,
        "cleaned at once, the open job notwithstanding: {seen:?}"
    );
    fleet.cleaned(placement_id).await?;
    tick(&fleet, start + 3_000).await?;
    assert_eq!(
        intents(&fleet).await?,
        ["admitted", "admitted"],
        "and the waiting request is placed"
    );
    fleet.finish().await
}

/// A withheld cleanup is not a try: three of them in a row do not leave the
/// placement to the pass once the agent does say "gone".
#[tokio::test]
async fn a_withheld_cleanup_does_not_use_up_the_workers_tries() -> Result<()> {
    let (fleet, runner, placement_id) = full_machine().await?;
    open_job_names(&fleet, &runner, 2).await?;
    let record = running_placement(&fleet, placement_id).await?;
    for _ in 0..5 {
        let answer =
            fleet::end_and_clean(&fleet.setup.app, &record, Fleet::container()?, false, true)
                .await?;
        assert_eq!(answer, placement::IssuedCommand::Withheld);
    }
    // The worker's own use of it: the row was failed by the branch above, and
    // the agent now reports the runner gone.
    job_ended(&fleet, &runner, 1).await?;
    let start = now_millis();
    tick(&fleet, start + 1_000).await?;
    gone(&fleet, placement_id).await?;
    tick(&fleet, start + 2_000).await?;
    assert_eq!(fleet.commands(placement_id, "cleanup").await?, 1);
    fleet.finish().await
}
