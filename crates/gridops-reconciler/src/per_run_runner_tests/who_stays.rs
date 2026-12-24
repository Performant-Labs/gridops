//! Which idle runner is the one that stays for a waiting plain job while a run
//! waits for a place (#409): one that can take the job, as far as anybody knows.
//! Not one GitHub shows offline, nor one GitHub has not shown listening yet.
//!
//! As in the parent's `queued_jobs`: in a full pool and on a full machine, by
//! whole reconciler passes on the real database file.

use std::collections::BTreeSet;

use gridops_core::idle_runner::{LastShown, runners_jobs_need};

use super::blocked_starts::{job_on, removed, two_provider_pool};
use super::queued_jobs::{self, BOTH, full, left, plain_job};
use super::silent_machines::another_run;
use super::*;

/// What GitHub answers when it is asked about `runner`.
async fn answers(setup: &Setup, runner: &str, code: u16, status: &str) -> Result<()> {
    let (path, id): (String, i64) = sqlx::query_as(
        "SELECT '/orgs/octo-org/actions/runners/'||github_runner_id,github_runner_id FROM runners WHERE id=?",
    )
    .bind(runner)
    .fetch_one(&setup.app.database)
    .await?;
    setup
        .github_registrations
        .runner_answers
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(
            path,
            (
                code,
                json!({ "id": id, "name": "runner", "os": "Linux", "status": status, "busy": false, "labels": [] }),
            ),
        );
    Ok(())
}

/// The only idle runner has lost its connection to GitHub, or never had one, and
/// its container still runs. A job that has been queued for more than two minutes
/// doesn't keep it from a run: it can't take the job. It goes by the same limits
/// as for any other waiting work, so not while it may still be connecting. A new
/// job keeps it: GitHub may have given it the job just before.
#[tokio::test]
async fn a_runner_github_shows_offline_stays_for_no_job_but_a_new_one() -> Result<()> {
    let mut wrong = Vec::new();
    for what in BOTH {
        for (case, connected, running, queued, stays) in [
            ("it never connected", false, 15, 60, false),
            ("it lost its connection", true, 15, 60, false),
            ("it may still be connecting", false, 5, 60, true),
            ("it may have a new job", false, 15, 0, true),
        ] {
            let (fleet, runners) = full(what, 1).await?;
            let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
            // `full` has let five minutes pass.
            later(database, running - 5).await?;
            if connected {
                seen_listening(setup).await?;
            }
            answers(setup, &runners[0], 200, "offline").await?;
            plain_job(database, 2000, queued, LABEL).await?;
            another_run(database, 100, 1).await?;
            // Offline for the registration limit of ten minutes, and more.
            for _ in 0..8 {
                fleet.pass().await?;
                the_clock_moves(2).await;
            }
            if removed(database, &runners[0]).await? == stays {
                wrong.push(format!("full {what:?}, {case}: it stays: {}", !stays));
            }
            fleet.finish().await?;
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    Ok(())
}

/// One runner has listened for long, the other's container has run for minutes
/// but it still connects, and GitHub has not been asked about it, or doesn't
/// answer. It is not the one that stays for the job: the one that listens is,
/// until GitHub has shown the other one listening too.
#[tokio::test]
async fn a_runner_github_has_not_shown_listening_stands_in_for_no_other() -> Result<()> {
    let mut wrong = Vec::new();
    for what in BOTH {
        for (listening, connecting) in [(0, 1), (1, 0)] {
            for code in [200, 500] {
                let (fleet, runners) = full(what, 2).await?;
                let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
                answers(setup, &runners[listening], 200, "online").await?;
                setup
                    .app
                    .sightings
                    .note(&runners[listening], sightings::Shown::Listening);
                the_clock_moves(3).await;
                answers(setup, &runners[connecting], code, "offline").await?;
                plain_job(database, 2000, 3, LABEL).await?;
                another_run(database, 100, 1).await?;
                let case = format!(
                    "full {what:?}, runner {listening} listens, GitHub answers {code} about the other"
                );
                for round in 1..=3 {
                    fleet.pass().await?;
                    let stay = left(database, &runners).await?;
                    if stay != [0, 1] {
                        wrong.push(format!("{case}, pass {round}: only {stay:?} stay"));
                        break;
                    }
                    the_clock_moves(2).await;
                }
                // Once it listens, one of the two goes for the run.
                answers(setup, &runners[connecting], 200, "online").await?;
                for _ in 0..3 {
                    fleet.pass().await?;
                    the_clock_moves(2).await;
                }
                let stay = left(database, &runners).await?.len();
                if stay != 1 {
                    wrong.push(format!("{case}, then it connects: {stay} stay"));
                }
                fleet.finish().await?;
            }
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    Ok(())
}

/// The warm runner is on the Mac, which is out of reach, so its removal would be
/// refused. It is not claimed for a run that waits: that would renew its row
/// every two minutes, and it would never have been idle for the pool's timeout.
#[tokio::test]
async fn a_runner_on_an_unreachable_mac_is_not_touched_for_a_run() -> Result<()> {
    let setup = setup(&format!(
        "{} UPDATE runner_pools SET min_count=1,desired_count=1 WHERE id='ci';
         INSERT INTO runners (id,pool_id,name,provider,os,architecture,status,busy,registered_at,created_at,updated_at)
           VALUES ('on-the-mac','ci','on-the-mac','tart','macos','arm64','online',0,1000,1000,1000);
         UPDATE runners SET container_id='tart-vm' WHERE id='on-the-mac';
         {}{}",
        two_provider_pool("ci", 1, 9),
        run(100, "pull_request", "topic"),
        job_on(1000, 100, 5, "linux"),
    ))
    .await?;
    let database = &setup.app.database;
    switch(database, true).await?;
    setup.manager.tart_down.store(true, Ordering::SeqCst);
    for round in 1..=3 {
        pass(&setup).await?;
        let row: (String, i64) =
            sqlx::query_as("SELECT status,updated_at FROM runners WHERE id='on-the-mac'")
                .fetch_one(database)
                .await?;
        assert_eq!(row, ("online".to_owned(), 1_000), "pass {round}");
    }
    setup.finish().await
}

/// The rows of built-in runners started from the web app say `linux` and `x64`,
/// whatever they run on. What the host is decides: Docker is Linux on the
/// server's own architecture, and Tart is macOS on arm64.
#[tokio::test]
async fn a_built_in_runner_takes_jobs_for_the_system_it_really_runs_on() -> Result<()> {
    let own = gridops_core::runner_arch_label().to_lowercase();
    let other = if own == "arm64" { "x64" } else { "arm64" };
    let setup = setup(&two_provider_pool("ci", 5, 9)).await?;
    let database = &setup.app.database;
    sql(
        database,
        &format!(
            "INSERT INTO runners (id,pool_id,name,provider,os,architecture,status,busy,registered_at,created_at,updated_at)
               VALUES ('docker','ci','docker','docker','linux','{other}','online',0,1,1,1),
                      ('tart','ci','tart','tart','linux','x64','online',0,1,1,1);
             {}{}",
            run(200, "pull_request", "topic"),
            job(2000, 200, 5, LABEL)
        ),
    )
    .await?;
    let mut wrong = Vec::new();
    for (labels, expected) in [
        (vec!["linux", own.as_str()], &["docker"][..]),
        (vec!["linux", other], &[]),
        (vec!["linux"], &["docker"]),
        (vec!["macos", "arm64"], &["tart"]),
        (vec!["macos", "x64"], &[]),
        (vec!["macos"], &["tart"]),
    ] {
        sqlx::query("UPDATE workflow_jobs SET labels=? WHERE id=2000")
            .bind(serde_json::to_string(&labels)?)
            .execute(database)
            .await?;
        let needed = needed(database, "ci").await?;
        if !needed.iter().eq(expected) {
            wrong.push(format!(
                "a job for {labels:?} needs {needed:?}, not {expected:?}"
            ));
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    setup.finish().await
}

async fn needed(database: &SqlitePool, pool: &str) -> Result<BTreeSet<String>> {
    let mut connection = database.acquire().await?;
    let new_since = now_millis() - 2 * MINUTE;
    let shown = LastShown::default();
    let needed = runners_jobs_need(&mut connection, pool, new_since, &shown);
    Ok(needed.await?.iter().cloned().collect())
}

/// Jobs that ask for all sorts of labels, in every repository and state: the
/// labels, the repository, the job's status and its run's.
fn all_sorts_of_jobs() -> impl Iterator<Item = (&'static str, i64, &'static str, &'static str)> {
    [
        r#"["self-hosted-linux-fast"]"#,
        r#"["Self-Hosted","Linux","SHARED"]"#,
        r#"["self-hosted"]"#,
        r#"["self-hosted-linux"]"#,
        r#"["self-hosted","linux","x64"]"#,
        r#"["self-hosted","linux","ARM64"]"#,
        r#"["self-hosted","macos"]"#,
        r#"["ubuntu-latest"]"#,
        r#"["shared","gpu"]"#,
        r#"["self-hosted-linux-fast--run-200"]"#,
        r#"["linux","self-hosted-linux-fast--run-200"]"#,
        r#"["self-hosted-linux-fast--run-201"]"#,
        "[]",
    ]
    .into_iter()
    .flat_map(|labels| [10, 11, 20].map(|repository| (labels, repository)))
    .flat_map(|(labels, repository)| {
        [
            ("queued", "in_progress"),
            ("waiting", "in_progress"),
            ("in_progress", "in_progress"),
            ("queued", "completed"),
        ]
        .map(|(job, run)| (labels, repository, job, run))
    })
}

/// `pool-gh` with `count` runners: the second is registered in repository 10,
/// the third runs on arm64, the fourth is registered in a repository of another
/// organization. Run 200 has plain job 2000, queued just now.
async fn all_sorts_of_runners(count: usize) -> Result<(Fleet, Vec<String>)> {
    let (fleet, runners) = full(BOTH[0], count).await?;
    let database = &fleet.setup.app.database;
    super::blocked_starts::add_platform(database, false, 8000).await?;
    let arm: String = sqlx::query_scalar(
        "SELECT id FROM pool_execution_profiles WHERE pool_id='pool-gh' AND architecture='arm64'",
    )
    .fetch_one(database)
    .await?;
    sql(
        database,
        &format!(
            "INSERT INTO installations (id,account_id,account_login,account_type,target_type,repository_selection,created_at,updated_at)
               VALUES (2,2,'other-org','Organization','Organization','all',1,1);
             INSERT INTO repositories (id,installation_id,owner,name,full_name,private,default_branch,html_url,last_synced_at,created_at,updated_at)
               VALUES (20,2,'other-org','tool','other-org/tool',0,'main','https://github.com/other-org/tool',1,1,1);
             UPDATE runners SET target_repository_id=10 WHERE id='{}';
             UPDATE runners SET target_repository_id=20 WHERE id='{}';
             DROP TRIGGER workload_intents_immutable_identity;
             UPDATE workload_intents SET profile_id='{arm}' WHERE workload_id='{}';",
            runners[1], runners[3], runners[2]
        ),
    )
    .await?;
    plain_job(database, 2000, 0, LABEL).await?;
    Ok((fleet, runners))
}

async fn set_job(
    database: &SqlitePool,
    (labels, repository, job, run): (&str, i64, &str, &str),
) -> Result<()> {
    sql(
        database,
        &format!(
            "UPDATE workflow_runs SET repository_id={repository},status='{run}' WHERE id=200;
             UPDATE workflow_jobs SET labels='{labels}',status='{job}' WHERE id=2000"
        ),
    )
    .await
}

/// The runners of a machine that a new job keeps from a run are those that the
/// claim for any other work holds back for it
/// ([`gridops_core::queued_jobs_runner_could_take!`]): the two reads say the same
/// of every runner and job.
#[tokio::test]
async fn a_run_and_other_work_agree_on_the_jobs_a_runner_could_take() -> Result<()> {
    const COULD_TAKE: &str = concat!(
        "SELECT r.id FROM runners r WHERE r.pool_id='pool-gh' AND r.status='online' AND EXISTS (SELECT 1 FROM ",
        gridops_core::queued_jobs_runner_could_take!(),
        ")"
    );
    let (fleet, _) = all_sorts_of_runners(4).await?;
    let database = &fleet.setup.app.database;
    let (mut wrong, mut seen) = (Vec::new(), BTreeSet::new());
    for sort in all_sorts_of_jobs() {
        set_job(database, sort).await?;
        let (arch, cutoff, now) = label_binds();
        let could: BTreeSet<String> = sqlx::query_scalar(COULD_TAKE)
            .bind(arch)
            .bind(cutoff)
            .bind(now)
            .fetch_all(database)
            .await?
            .into_iter()
            .collect();
        let needed = needed(database, "pool-gh").await?;
        if needed != could {
            wrong.push(format!(
                "{sort:?}: {needed:?} are kept, and {could:?} could take it"
            ));
        }
        seen.insert(could);
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    assert!(seen.len() > 4, "the setup: the jobs differ: {seen:?}");
    fleet.finish().await
}

/// The pick for waiting work reads many runners at once, the claim one by its own
/// statement. The pick finds exactly the runners the claim would take, longest
/// unchanged first: for runners of all sorts, some of them busy, just changed,
/// still connecting or named by a job, whatever the queued job asks for, new or
/// old, and whether a plain start request waits, a run's, both or none.
#[tokio::test]
async fn the_pick_finds_exactly_the_runners_the_claim_takes() -> Result<()> {
    let (fleet, runners) = all_sorts_of_runners(10).await?;
    let database = &fleet.setup.app.database;
    let [plain_request, run_request] = [&runners[8], &runners[9]];
    // Each has been unchanged for a time of its own, the last for the longest.
    for (age, runner) in runners.iter().enumerate() {
        let at = now_millis() - i64::try_from(age + 3)? * MINUTE;
        sql(
            database,
            &format!("UPDATE runners SET registered_at={at},updated_at={at} WHERE id='{runner}'"),
        )
        .await?;
    }
    let now = now_millis();
    sql(
        database,
        &format!(
            "UPDATE runners SET busy=1 WHERE id='{}';
             UPDATE runners SET registered_at={now} WHERE id='{}';
             UPDATE runners SET status='starting' WHERE id IN ('{plain_request}','{run_request}');
             {}{}{}
             UPDATE workflow_jobs SET status='in_progress',runner_name=(SELECT name FROM runners WHERE id='{}') WHERE id=3000;
             UPDATE workflow_jobs SET status='completed',completed_at={now},updated_at={now} WHERE id=3001;
             UPDATE runners SET updated_at={now},last_job_id=3001 WHERE id='{}';",
            runners[4],
            runners[6],
            run(300, "pull_request", "topic"),
            job(3000, 300, 5, LABEL),
            job(3001, 300, 5, LABEL),
            runners[7],
            runners[5],
        ),
    )
    .await?;
    let shown = LastShown {
        listening: runners.iter().cloned().collect(),
        ..LastShown::default()
    };
    let (mut wrong, mut seen) = (Vec::new(), BTreeSet::new());
    for (plain_waits, run_waits) in [(false, false), (true, false), (false, true), (true, true)] {
        let status = |waits| if waits { "queued" } else { "admitted" };
        sql(
            database,
            &format!(
                "UPDATE runners SET target_run_id={} WHERE id='{run_request}';
                 UPDATE workload_intents SET status='{}' WHERE workload_id='{plain_request}';
                 UPDATE workload_intents SET status='{}' WHERE workload_id='{run_request}';",
                if run_waits { "100" } else { "NULL" },
                status(plain_waits),
                status(run_waits),
            ),
        )
        .await?;
        for sort in all_sorts_of_jobs() {
            set_job(database, sort).await?;
            for minutes in [0, 60] {
                let now = now_millis();
                sql(
                    database,
                    &format!(
                        "UPDATE workflow_jobs SET updated_at={} WHERE id=2000",
                        now - minutes * MINUTE
                    ),
                )
                .await?;
                let mut connection = database.acquire().await?;
                let (picked, _) =
                    idle_fleet_runners(&mut connection, "pool-gh", now, &shown, false).await?;
                drop(connection);
                let picked = picked.into_iter().map(|(id, _)| id).collect::<Vec<_>>();
                let mut taken = Vec::new();
                for runner in runners.iter().rev() {
                    let mut transaction = database.begin_with("BEGIN IMMEDIATE").await?;
                    let claim =
                        claim_for_waiting_work(&mut transaction, "pool-gh", runner, &shown, false)
                            .await?;
                    transaction.rollback().await?;
                    if claim == per_run::Claim::Taken {
                        taken.push(runner.clone());
                    }
                }
                if picked != taken {
                    wrong.push(format!(
                        "a plain request waits: {plain_waits}, a run's: {run_waits}, {sort:?} for {minutes} minutes: picked {picked:?}, not {taken:?}"
                    ));
                }
                seen.insert(taken);
            }
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    assert!(seen.len() > 6, "the setup: the answers differ: {seen:?}");
    fleet.finish().await
}

/// Both runners were seen listening an hour ago, and nobody has asked GitHub
/// since. One has lost its connection meanwhile. It is not the one that stays for
/// the job because of what GitHub showed then: the other one stays.
#[tokio::test]
async fn a_sighting_of_an_hour_ago_lets_no_runner_stand_in() -> Result<()> {
    let mut wrong = Vec::new();
    for what in BOTH {
        for (listening, lost) in [(0, 1), (1, 0)] {
            let (fleet, runners) = full(what, 2).await?;
            let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
            seen_listening(setup).await?;
            the_clock_moves(60).await;
            for _ in 0..2 {
                fleet.pass().await?;
                the_clock_moves(1).await;
            }
            answers(setup, &runners[lost], 200, "offline").await?;
            plain_job(database, 2000, 3, LABEL).await?;
            another_run(database, 100, 1).await?;
            for round in 1..=3 {
                fleet.pass().await?;
                if removed(database, &runners[listening]).await? {
                    wrong.push(format!(
                        "full {what:?}, runner {listening} listens: removed in pass {round}"
                    ));
                    break;
                }
                the_clock_moves(2).await;
            }
            fleet.finish().await?;
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    Ok(())
}

/// Two processes at once, as during a deploy, want room on a full machine for the
/// one request of a run. The first has claimed a runner and still asks GitHub to
/// remove it, so its row is in service. The second takes no other runner for the
/// same request. When the first is done, one runner is gone.
#[tokio::test]
async fn two_processes_give_up_one_runner_for_a_request_on_a_full_machine() -> Result<()> {
    let (fleet, runners) = full(queued_jobs::Full::Machine, 2).await?;
    let (setup, database) = (&fleet.setup, &fleet.setup.app.database);
    let other = setup.second_reconciler().await?;
    github_shows(setup, "online", false).await?;
    another_run(database, 100, 1).await?;
    // The run's request is made, and both runners are first seen listening.
    fleet.pass().await?;
    assert_eq!(left(database, &runners).await?, [0, 1], "the setup");
    for runner in &runners {
        other.sightings.note(runner, sightings::Shown::Listening);
    }
    the_clock_moves(3).await;

    let pool = load_pool(database, "pool-gh").await?.context("the pool")?;
    let claim = claim_idle_fleet_runner(&setup.app, &pool, &runners[0], false).await?;
    assert_eq!(claim, per_run::Claim::Taken, "the setup");
    fleet.fresh().await?;
    tokio::time::timeout(PASS_LIMIT, run_pass(&other)).await?;
    assert_eq!(
        left(database, &runners).await?,
        [0, 1],
        "the second process gave up another runner"
    );

    // The first process ends its work. The place is on its way back then. (The
    // pool keeps one plain runner, so no request for another waits too.)
    let now = now_millis();
    sql(
        database,
        &format!(
            "UPDATE runners SET status='deleted',deleted_at={now},updated_at={now} WHERE id='{}';
             UPDATE runner_pools SET min_count=1,desired_count=1 WHERE id='pool-gh'",
            runners[0]
        ),
    )
    .await?;
    for reconciler in [&other, &setup.app] {
        the_clock_moves(2).await;
        fleet.fresh().await?;
        tokio::time::timeout(PASS_LIMIT, run_pass(reconciler)).await?;
    }
    assert_eq!(left(database, &runners).await?, [1]);
    other.database.close().await;
    fleet.finish().await
}
