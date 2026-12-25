//! A run's turn in a pool of repositories on fleet machines (#437). Three things
//! are told apart by repository there, and none of them may let a younger plain
//! job go before a run, or let a run hold back jobs for nothing: which request a
//! machine takes first (a repository can be prioritised), which machines may
//! serve a repository, and where the next plain runner is registered.
//!
//! Whole reconciler passes on the real database file, and the admission of the
//! requests that wait.

use gridops_core::fleet::{FleetService, Principal};

use super::blocked_starts::{SECOND_HOST, add_platform, heard, last_heard, rows_in_service};
use super::machines_route::of_two_repositories;
use super::plain_behind_runs::{asked_for, machine, plain_jobs, taken};
use super::*;

/// How many runners each machine has room for.
async fn room(database: &SqlitePool, runners: i64) -> Result<()> {
    sql(
        database,
        &format!("UPDATE host_resource_domains SET cpu_millis={runners}000"),
    )
    .await
}

/// `queue` is about repository 11, not 10.
fn in_repository_11(run: i64, queue: &str) -> String {
    format!("{queue}UPDATE workflow_runs SET repository_id=11 WHERE id={run};")
}

/// Run `id` of `repository` with one plain job, for `label`, which has waited
/// `minutes`.
fn plain(id: i64, repository: i64, minutes: i64, label: &str) -> String {
    let queue = format!(
        "{}{}",
        run(id, "pull_request", "topic"),
        job(id * 10, id, minutes, label)
    );
    if repository == 11 {
        in_repository_11(id, &queue)
    } else {
        queue
    }
}

/// `pool-gh` serves repositories 10 and 11 on a machine that prepares eight
/// runners at a time, with `queue` (SQL) waiting.
async fn two_repositories(queue: &str) -> Result<Fleet> {
    let fleet = machine(8, queue).await?;
    of_two_repositories(&fleet.setup.app.database).await?;
    Ok(fleet)
}

const PRIORITISED: &str = "INSERT INTO runner_pool_priority_repositories (pool_id,repository_id,created_at) VALUES ('pool-gh',11,1);";

/// The machines take what they can of the requests that wait. Answers how many were
/// admitted and how many still wait.
async fn admit(fleet: &Fleet) -> Result<(usize, usize)> {
    fleet.fresh().await?;
    let report = FleetService::new(fleet.setup.app.database.clone())
        .admit_queued(&Principal::Reconciler, 100)
        .await?;
    Ok((report.admitted, report.queued))
}

// ---------------------------------------------------------------------------
// Which request a machine takes first
// ---------------------------------------------------------------------------

/// A run's request waits for the full machine, and a younger plain one behind it,
/// whose repository goes first in the pool: it is prioritised, or it has a job
/// that has waited for long. The place that comes free is the run's.
#[tokio::test]
async fn a_younger_job_of_a_prioritised_repository_does_not_go_before_a_run() -> Result<()> {
    let mut wrong = Vec::new();
    for (why, first) in [
        ("prioritised", PRIORITISED.to_owned()),
        ("an old job", plain(300, 11, 30, "ubuntu-latest")),
    ] {
        let fleet = two_repositories(&waiting_run(100, 1, 5)).await?;
        let database = &fleet.setup.app.database;
        sql(database, &first).await?;
        room(database, 0).await?;
        fleet.pass().await?;
        sql(database, &plain(210, 11, 1, LABEL)).await?;
        fleet.pass().await?;
        assert_eq!(
            asked_for(database).await?,
            [Some(100), None],
            "the setup, {why}: both requests wait"
        );
        room(database, 1).await?;
        fleet.pass().await?;
        let order = taken(database).await?;
        if order != [Some(100)] {
            wrong.push(format!("{why}: the machine took {order:?}"));
        }
        fleet.finish().await?;
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    Ok(())
}

/// The run beside the two plain requests of a case.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Beside {
    Nothing,
    ARun,
    /// Its runner is gone, and its request is still there for a moment (#295).
    ARunnerThatIsGone,
    /// It needs the pool's other platform.
    ARunElsewhere,
}

/// The last plain request for a runner of `repository` on `architecture`, and the job
/// of run 100 it was made for, are for that run's own runner from now on. A pool
/// asks for a run only once no older plain request waits, but a start that is
/// tried again has the turn of the one that failed.
async fn becomes_the_runs(
    database: &SqlitePool,
    repository: i64,
    architecture: &str,
) -> Result<()> {
    let label = per_run(100);
    sql(
        database,
        &format!(
            "UPDATE workflow_jobs SET labels=json_array('{label}') WHERE run_id=100;
             UPDATE runners SET target_run_id=100,target_run_label='{label}'
              WHERE rowid=(SELECT MAX(rowid) FROM runners WHERE pool_id='pool-gh' AND status='starting'
                             AND target_repository_id={repository} AND architecture='{architecture}')"
        ),
    )
    .await
}

/// Which request the machines take first, by when each was made: a plain one of
/// repository 10, a plain one of the prioritised repository 11, and a run's. Only
/// behind a run's request on the same platform does the priority not count.
#[tokio::test]
async fn the_priority_of_a_repository_counts_but_behind_a_run() -> Result<()> {
    use Beside::{ARun, ARunElsewhere, ARunnerThatIsGone, Nothing};
    let mut wrong = Vec::new();
    // When the requests were made: plain, prioritised, the run's.
    for (beside, [plain_at, prioritised_at, run_at], expected) in [
        (Nothing, [1, 2, 0], &["prioritised", "plain"][..]),
        (ARun, [1, 2, 3], &["prioritised", "plain", "run"]),
        (ARun, [1, 3, 2], &["plain", "run", "prioritised"]),
        (ARun, [2, 3, 1], &["run", "plain", "prioritised"]),
        // Made in the same moment, it is not behind.
        (ARun, [1, 2, 2], &["prioritised", "plain", "run"]),
        (ARunnerThatIsGone, [2, 3, 1], &["prioritised", "plain"]),
        (ARunElsewhere, [2, 3, 1], &["prioritised", "run", "plain"]),
    ] {
        let what = format!("{beside:?}, made at {plain_at}, {prioritised_at}, {run_at}");
        let on = |system: &str| format!("{LABEL}\",\"{system}");
        let its_job = match beside {
            Nothing => String::new(),
            ARun | ARunnerThatIsGone => plain(100, 10, 1, &on("x64")),
            ARunElsewhere => plain(100, 10, 1, &on("arm64")),
        };
        let fleet = machine(
            8,
            &format!(
                "{}{}{its_job}",
                plain(200, 10, 3, &on("x64")),
                plain(210, 11, 2, &on("x64"))
            ),
        )
        .await?;
        let database = &fleet.setup.app.database;
        add_platform(database, false, 8000).await?;
        sql(database, "UPDATE fleet_hosts SET max_pending_prepares=8").await?;
        of_two_repositories(database).await?;
        sql(database, PRIORITISED).await?;
        room(database, 0).await?;
        fleet.pass().await?;
        assert_eq!(
            asked_for(database).await?,
            vec![None; if beside == Nothing { 2 } else { 3 }],
            "the setup, {what}: the requests wait"
        );
        if beside != Nothing {
            let elsewhere = beside == ARunElsewhere;
            becomes_the_runs(database, 10, if elsewhere { "ARM64" } else { "X64" }).await?;
        }
        if beside == ARunnerThatIsGone {
            sql(
                database,
                "UPDATE runners SET status='failed' WHERE target_run_id=100",
            )
            .await?;
        }
        sql(
            database,
            &format!(
                "UPDATE workload_intents SET created_at=(SELECT CASE WHEN r.target_run_id IS NOT NULL THEN {run_at}
                     WHEN r.target_repository_id=11 THEN {prioritised_at} ELSE {plain_at} END
                   FROM runners r WHERE r.id=workload_id)"
            ),
        )
        .await?;
        room(database, 8).await?;
        admit(&fleet).await?;
        let order: Vec<String> = sqlx::query_scalar(
            "SELECT CASE WHEN r.target_run_id IS NOT NULL THEN 'run'
                         WHEN r.target_repository_id=11 THEN 'prioritised' ELSE 'plain' END
               FROM workload_placements p JOIN runners r ON r.id=p.workload_id ORDER BY p.rowid",
        )
        .fetch_all(database)
        .await?;
        if order != expected {
            wrong.push(format!("{what}: {order:?}, not {expected:?}"));
        }
        fleet.finish().await?;
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    Ok(())
}

/// Makes room for one runner on the machine at the moment admission writes down
/// why the run's request waits: after it was looked at, before the next one is.
async fn room_comes_after_the_run_was_looked_at(database: &SqlitePool) -> Result<()> {
    sql(
        database,
        "UPDATE workload_intents SET reason_code=NULL WHERE workload_id=(SELECT id FROM runners WHERE target_run_id=100);
         CREATE TRIGGER room_comes AFTER UPDATE OF reason_code ON workload_intents
           WHEN NEW.reason_code IS NOT NULL AND NEW.workload_id=(SELECT id FROM runners WHERE target_run_id=100)
           BEGIN UPDATE host_resource_domains SET cpu_millis=1000; END;",
    )
    .await
}

/// Room comes free while admission goes through the requests: the run's was looked
/// at just before, and a younger plain one comes next. The run gets the room.
#[tokio::test]
async fn room_that_comes_free_behind_a_runs_request_is_the_runs() -> Result<()> {
    let fleet = machine(8, &waiting_run(100, 1, 8)).await?;
    let database = &fleet.setup.app.database;
    room(database, 0).await?;
    fleet.pass().await?;
    sql(database, &plain_jobs(&[3])).await?;
    fleet.pass().await?;
    assert_eq!(asked_for(database).await?, [Some(100), None], "the setup");
    room_comes_after_the_run_was_looked_at(database).await?;
    assert_eq!(admit(&fleet).await?, (1, 1));
    assert_eq!(taken(database).await?, [Some(100)]);
    fleet.finish().await
}

/// The same, but the plain request is older than the run's, which was looked at
/// first because its repository is prioritised. It keeps its turn.
#[tokio::test]
async fn nor_does_the_run_take_that_room_from_an_older_plain_request() -> Result<()> {
    let fleet = two_repositories(&format!(
        "{}{}",
        plain(200, 10, 8, LABEL),
        plain(100, 11, 3, LABEL)
    ))
    .await?;
    let database = &fleet.setup.app.database;
    sql(database, PRIORITISED).await?;
    room(database, 0).await?;
    fleet.pass().await?;
    becomes_the_runs(database, 11, "X64").await?;
    // Repository 10's was made first.
    sql(
        database,
        "UPDATE workload_intents SET created_at=(SELECT r.target_repository_id FROM runners r WHERE r.id=workload_id)",
    )
    .await?;
    let mut asked = asked_for(database).await?;
    asked.sort_unstable();
    assert_eq!(asked, [None, Some(100)], "the setup");
    room_comes_after_the_run_was_looked_at(database).await?;
    admit(&fleet).await?;
    assert_eq!(taken(database).await?, [None]);
    fleet.finish().await
}

// ---------------------------------------------------------------------------
// Which machines may serve the run's repository
// ---------------------------------------------------------------------------

/// Whether machine `host` may run repository 11's runners from now on.
async fn grant(database: &SqlitePool, host: &str, granted: bool) -> Result<()> {
    let revoked = if granted { "NULL" } else { "1" };
    sql(
        database,
        &format!(
            "UPDATE host_target_grants SET revoked_at={revoked} WHERE host_id='{host}'
                AND target_id=(SELECT id FROM fleet_ci_targets WHERE kind='github_repository' AND repository_id=11)"
        ),
    )
    .await
}

/// Run 100 of repository 11, with two jobs, is older than two plain jobs of
/// repository 10.
fn a_run_and_two_plain_jobs() -> String {
    format!(
        "{}{}",
        in_repository_11(100, &waiting_run(100, 2, 8)),
        plain_jobs(&[3, 2])
    )
}

/// No machine may serve the run's repository, or only without the Docker socket that
/// the platform needs: the plain jobs behind it start at once, and the run asks for
/// nothing. As soon as the machine may, the run goes first again.
#[tokio::test]
async fn a_run_no_machine_may_serve_holds_back_no_plain_job() -> Result<()> {
    for what in ["granted nothing", "granted no Docker socket"] {
        let fleet = two_repositories(&a_run_and_two_plain_jobs()).await?;
        let database = &fleet.setup.app.database;
        if what == "granted nothing" {
            grant(database, HOST, false).await?;
        } else {
            sql(
                database,
                "UPDATE host_target_grants SET allow_docker_socket=0
                  WHERE target_id=(SELECT id FROM fleet_ci_targets WHERE kind='github_repository' AND repository_id=11)",
            )
            .await?;
        }
        for _ in 0..2 {
            fleet.pass().await?;
        }
        assert_eq!(
            (
                taken(database).await?,
                rows_in_service(database, "pool-gh", Some(100)).await?
            ),
            (vec![None, None], 0),
            "{what}: (what the machine took, the run's runners)"
        );

        room(database, 3).await?;
        sql(database, &plain(210, 10, 1, LABEL)).await?;
        grant(database, HOST, true).await?;
        sql(
            database,
            "UPDATE host_target_grants SET allow_docker_socket=1",
        )
        .await?;
        fleet.pass().await?;
        assert_eq!(
            taken(database).await?,
            [None, None, Some(100)],
            "{what} until now"
        );
        fleet.finish().await?;
    }
    Ok(())
}

/// The machines that took run 100's runner.
async fn machines_of_the_run(database: &SqlitePool) -> Result<Vec<String>> {
    Ok(sqlx::query_scalar(
        "SELECT p.host_id FROM workload_placements p JOIN runners r ON r.id=p.workload_id
          WHERE r.target_run_id=100",
    )
    .fetch_all(database)
    .await?)
}

/// Two platforms run the run's job, and only the machine of one may serve its
/// repository. The run gets its runner there, though the other has more room, also in
/// a pool that would use the built-in host first or after the machines, were it on.
#[tokio::test]
async fn a_run_goes_to_the_platform_that_may_serve_its_repository() -> Result<()> {
    for placement in ["machines", "machines_first", "host_first"] {
        for (may_serve, other) in [(HOST, SECOND_HOST), (SECOND_HOST, HOST)] {
            let fleet = two_repositories("").await?;
            let database = &fleet.setup.app.database;
            add_platform(database, false, 8000).await?;
            sql(
                database,
                &format!(
                    "UPDATE settings SET value='false' WHERE key='{}';
                     UPDATE pool_execution_profiles SET placement='{placement}';
                     UPDATE host_resource_domains SET cpu_millis=CASE host_id WHEN '{other}' THEN 8000 ELSE 1000 END",
                    gridops_core::builtin_host::SETTING_KEY
                ),
            )
            .await?;
            for host in [HOST, SECOND_HOST] {
                grant(database, host, host == may_serve).await?;
            }
            sql(database, &in_repository_11(100, &waiting_run(100, 1, 5))).await?;
            for _ in 0..2 {
                fleet.pass().await?;
            }
            assert_eq!(
                machines_of_the_run(database).await?,
                [may_serve],
                "{placement}"
            );
            fleet.finish().await?;
        }
    }
    Ok(())
}

/// The platform with the most room takes work, but not on the machine that may serve
/// the run: that one is paused. The run goes to the other platform's machine, which may
/// serve it and has room for one.
#[tokio::test]
async fn a_run_goes_where_the_machine_that_may_serve_it_takes_work() -> Result<()> {
    let mut fleet = machine(8, "").await?;
    let other = fleet.add_machine(1, 8000).await?.to_string();
    let database = &fleet.setup.app.database;
    of_two_repositories(database).await?;
    add_platform(database, false, 1000).await?;
    grant(database, &other, false).await?;
    sql(
        database,
        &format!(
            "UPDATE fleet_hosts SET lifecycle_state='paused',authority_expires_at=NULL WHERE id='{HOST}'"
        ),
    )
    .await?;
    sql(database, &in_repository_11(100, &waiting_run(100, 1, 5))).await?;
    for _ in 0..2 {
        heard(database, &other).await?;
        heard(database, SECOND_HOST).await?;
        pass(&fleet.setup).await?;
    }
    assert_eq!(machines_of_the_run(database).await?, [SECOND_HOST]);
    fleet.finish().await
}

/// An older run that waits is not asked again for a younger plain request that finds
/// no room either: that one only has a reason to note.
#[tokio::test]
async fn a_waiting_run_is_not_asked_again_while_there_is_no_room() -> Result<()> {
    let fleet = machine(8, &waiting_run(100, 1, 8)).await?;
    let database = &fleet.setup.app.database;
    room(database, 0).await?;
    fleet.pass().await?;
    sql(database, &plain_jobs(&[3])).await?;
    fleet.pass().await?;
    assert_eq!(asked_for(database).await?, [Some(100), None], "the setup");
    sql(
        database,
        "UPDATE workload_intents SET reason_code=NULL
          WHERE workload_id IN (SELECT id FROM runners WHERE target_run_id IS NULL);
         CREATE TABLE asked_again (request TEXT);
         CREATE TRIGGER asked_again AFTER UPDATE ON workload_intents
           WHEN NEW.workload_id=(SELECT id FROM runners WHERE target_run_id=100)
           BEGIN INSERT INTO asked_again VALUES (NEW.id); END;",
    )
    .await?;
    assert_eq!(admit(&fleet).await?, (0, 2));
    let asked: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM asked_again")
        .fetch_one(database)
        .await?;
    assert_eq!(asked, 0, "writes to the run's request");
    fleet.finish().await
}

/// The machine loses the run's repository while the run's request waits. The
/// request goes, and the plain jobs behind the run get theirs.
#[tokio::test]
async fn the_request_of_a_run_no_machine_may_serve_any_more_is_withdrawn() -> Result<()> {
    let fleet = two_repositories(&a_run_and_two_plain_jobs()).await?;
    let database = &fleet.setup.app.database;
    room(database, 0).await?;
    fleet.pass().await?;
    assert_eq!(asked_for(database).await?, [Some(100)], "the setup");
    grant(database, HOST, false).await?;
    for _ in 0..2 {
        fleet.pass().await?;
    }
    assert_eq!(
        asked_for(database).await?,
        [None, None],
        "asked for once the machine may not serve the run"
    );
    fleet.finish().await
}

/// One machine may serve the run's repository, and another, which has room, may
/// not. While the first is full, silent for however long or paused, the run keeps its
/// turn: the plain jobs behind it don't start on the other. When it is back, the run
/// is the first it takes.
#[tokio::test]
async fn a_run_keeps_its_turn_while_its_machine_is_full_or_away() -> Result<()> {
    let mut wrong = Vec::new();
    for state in ["full", "away", "silent", "paused"] {
        let mut fleet = machine(8, &a_run_and_two_plain_jobs()).await?;
        let other = fleet.add_machine(1, 8000).await?.to_string();
        let database = &fleet.setup.app.database;
        sql(database, "UPDATE fleet_hosts SET max_pending_prepares=8").await?;
        of_two_repositories(database).await?;
        grant(database, &other, false).await?;
        let change = match state {
            "full" => {
                format!("UPDATE host_resource_domains SET cpu_millis=0 WHERE host_id='{HOST}'")
            }
            "paused" => format!(
                "UPDATE fleet_hosts SET lifecycle_state='paused',authority_expires_at=NULL WHERE id='{HOST}'"
            ),
            _ => String::new(),
        };
        sql(database, &change).await?;
        for _ in 0..2 {
            match state {
                "full" => heard(database, HOST).await?,
                "away" => last_heard(database, HOST, 9).await?,
                "silent" => last_heard(database, HOST, 11).await?,
                _ => {}
            }
            heard(database, &other).await?;
            pass(&fleet.setup).await?;
        }
        let order = taken(database).await?;
        if !order.is_empty() {
            wrong.push(format!("{state}: the machines took {order:?}"));
        }

        // It is back, with room for one runner, and the other machine is full.
        sql(
            database,
            &format!(
                "UPDATE fleet_hosts SET lifecycle_state='active';
                 UPDATE host_resource_domains SET cpu_millis=CASE host_id WHEN '{HOST}' THEN 1000 ELSE 0 END;"
            ),
        )
        .await?;
        fleet.pass().await?;
        let order = taken(database).await?;
        if order != [Some(100)] {
            wrong.push(format!("{state}, and back: the machines took {order:?}"));
        }
        fleet.finish().await?;
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    Ok(())
}

/// The only machine that may serve the run has been silent for eleven minutes, or is
/// paused, and the other one is full. A younger plain job of another repository, which
/// both may serve, waits meanwhile. The machine comes back with one place, and
/// admission places what waits before the pool asks for anything: the run gets it.
#[tokio::test]
async fn the_place_of_the_machine_that_is_back_is_the_runs() -> Result<()> {
    let mut wrong = Vec::new();
    for state in ["silent", "paused"] {
        let mut fleet = machine(8, &in_repository_11(100, &waiting_run(100, 1, 8))).await?;
        let other = fleet.add_machine(1, 0).await?.to_string();
        let database = &fleet.setup.app.database;
        of_two_repositories(database).await?;
        grant(database, &other, false).await?;
        if state == "paused" {
            sql(
                database,
                &format!(
                    "UPDATE fleet_hosts SET lifecycle_state='paused',authority_expires_at=NULL WHERE id='{HOST}'"
                ),
            )
            .await?;
        }
        for waiting in [String::new(), plain(210, 10, 1, LABEL), String::new()] {
            sql(database, &waiting).await?;
            if state == "silent" {
                last_heard(database, HOST, 11).await?;
            }
            heard(database, &other).await?;
            pass(&fleet.setup).await?;
        }
        let asked = asked_for(database).await?;
        if !asked.contains(&None) {
            wrong.push(format!("{state}: the plain job does not wait: {asked:?}"));
        }
        sql(database, "UPDATE fleet_hosts SET lifecycle_state='active'").await?;
        sql(
            database,
            &format!("UPDATE host_resource_domains SET cpu_millis=1000 WHERE host_id='{HOST}'"),
        )
        .await?;
        fleet.pass().await?;
        let order = taken(database).await?;
        if order != [Some(100)] {
            wrong.push(format!("{state}, and back: the machine took {order:?}"));
        }
        fleet.finish().await?;
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    Ok(())
}

/// No machine takes work now, away or paused. A run that a machine may serve once
/// it is back still goes before the plain jobs behind it, so they ask for nothing.
/// Behind a run that none may serve they do.
#[tokio::test]
async fn while_no_machine_takes_work_only_a_run_one_may_serve_holds_the_platform() -> Result<()> {
    let mut wrong = Vec::new();
    for state in ["away", "paused"] {
        for granted in [true, false] {
            let fleet = two_repositories(&a_run_and_two_plain_jobs()).await?;
            let database = &fleet.setup.app.database;
            grant(database, HOST, granted).await?;
            for _ in 0..2 {
                last_heard(database, HOST, 1).await?;
                if state == "paused" {
                    sql(
                        database,
                        "UPDATE fleet_hosts SET lifecycle_state='paused',authority_expires_at=NULL",
                    )
                    .await?;
                }
                pass(&fleet.setup).await?;
            }
            let asked = asked_for(database).await?;
            let expected = if granted { vec![] } else { vec![None, None] };
            if asked != expected {
                wrong.push(format!("{state}, granted: {granted}: asked for {asked:?}"));
            }
            fleet.finish().await?;
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    Ok(())
}
