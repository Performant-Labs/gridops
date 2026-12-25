//! A pool that is first on shared machines asks for a machine for every job that waits
//! (#472): with one open request at a time, a place that came free before the next pass
//! went to an ordinary pool, 5 times in one merge batch of 2026-12-24.

use super::*;

/// A full machine: three ordinary runners at work, and `jobs` ordinary jobs that have waited
/// nine minutes. Beside it the merge pool, for at most `most` runners, each for one run.
async fn full_machine(
    first: bool,
    jobs: i64,
    most: i64,
) -> Result<(Fleet, Vec<(String, PlacementId)>)> {
    let (fleet, runners) = fleet_with(3, 9).await?;
    room(&fleet, 3).await?;
    add_merge_pool(&fleet, first).await?;
    sql(
        database(&fleet),
        &format!(
            "UPDATE runners SET status='busy',busy=1 WHERE pool_id='pool-gh';
             UPDATE runner_pools SET per_run_runners=1,max_count={most} WHERE id='pool-first'"
        ),
    )
    .await?;
    for id in 0..jobs {
        plain_job(&fleet, 200 + id, 9, LABEL).await?;
    }
    Ok((fleet, runners))
}

/// Merge run `id`, `jobs` jobs of which have waited `minutes` for runners of their own.
async fn merge_run(fleet: &Fleet, id: i64, jobs: i64, minutes: i64) -> Result<()> {
    let label = format!("first--run-{id}");
    let jobs: String = (0..jobs)
        .map(|index| job(id * 10 + index, id, minutes, &label))
        .collect();
    sql(
        database(fleet),
        &(run(id, "merge_group", "gh-readonly-queue/main/pr-1") + &jobs),
    )
    .await
}

/// The merge pool serves repositories 10 and 11, and the machine may serve both.
async fn of_two_repositories(fleet: &Fleet) -> Result<()> {
    use gridops_core::fleet::{CiTarget, ExternalId, targets};
    sql(
        database(fleet),
        "UPDATE runner_pools SET scope='repository',repository_id=10 WHERE id='pool-first';
         INSERT INTO runner_pool_repositories (pool_id,repository_id,created_at)
           VALUES ('pool-first',10,1),('pool-first',11,2);",
    )
    .await?;
    for repository in [10, 11] {
        let target = targets::ensure_target(
            database(fleet),
            &CiTarget::GithubRepository {
                installation_id: ExternalId::new(1)?,
                repository_id: ExternalId::new(repository)?,
            },
        )
        .await?;
        targets::link_pool_target(database(fleet), "pool-first", &target).await?;
        sql(
            database(fleet),
            &format!(
                "INSERT OR IGNORE INTO host_target_grants (host_id,target_id,allow_schedule,allow_docker_socket,revision)
                   SELECT id,'{target}',1,1,1 FROM fleet_hosts;
                 INSERT OR IGNORE INTO profile_ci_targets (profile_id,target_id,enabled)
                   SELECT id,'{target}',1 FROM pool_execution_profiles WHERE pool_id='pool-first';"
            ),
        )
        .await?;
    }
    Ok(())
}

/// The merge pool has a second platform, arm64, on the same machine.
async fn add_arm64(fleet: &Fleet) -> Result<()> {
    sql(
        database(fleet),
        &format!(
            "INSERT INTO pool_execution_profiles (id,pool_id,name,revision,enabled,runtime_kind,execution_os,architecture,mode,
                 requires_docker_socket,all_authorized_hosts,image,labels_json,cpu_millis,memory_mib,disk_bytes,placement,config_json,created_at,updated_at)
               SELECT 'c1000000-0000-4000-8000-000000000004',pool_id,'arm64',revision,enabled,runtime_kind,execution_os,'arm64',mode,
                 requires_docker_socket,all_authorized_hosts,image,labels_json,cpu_millis,memory_mib,disk_bytes,placement,config_json,3,3
                 FROM pool_execution_profiles WHERE pool_id='pool-first';
             INSERT INTO profile_ci_targets (profile_id,target_id,enabled)
               SELECT 'c1000000-0000-4000-8000-000000000004',target_id,1 FROM profile_ci_targets LIMIT 1;
             INSERT INTO host_backends (id,host_id,domain_id,runtime_kind,execution_os,architecture,readiness,enabled,
                 capabilities_json,last_probed_at,probe_epoch,probe_session_id,probe_boot_id,probe_incarnation,created_at,updated_at)
               SELECT 'b3000000-0000-4000-8000-000000000004',host_id,domain_id,runtime_kind,execution_os,'arm64',readiness,enabled,
                 json_set(capabilities_json,'$.architecture','arm64'),last_probed_at,probe_epoch,probe_session_id,
                 probe_boot_id,probe_incarnation,created_at,updated_at
                 FROM host_backends WHERE host_id='{HOST}'"
        ),
    )
    .await
}

/// The runs of the requests in the merge pool's line, the first first; `None` for a plain one.
async fn line(fleet: &Fleet) -> Result<Vec<Option<i64>>> {
    Ok(sqlx::query_scalar(
        "SELECT r.target_run_id FROM workload_intents i JOIN runners r ON r.id=i.workload_id
          WHERE i.pool_id='pool-first' AND i.status='queued' ORDER BY i.created_at,i.id",
    )
    .fetch_all(database(fleet))
    .await?)
}

/// The same for those a machine took, in the order it took them.
async fn placed(fleet: &Fleet) -> Result<Vec<Option<i64>>> {
    Ok(sqlx::query_scalar(
        "SELECT r.target_run_id FROM workload_placements p JOIN runners r ON r.id=p.workload_id
          WHERE r.pool_id='pool-first' ORDER BY p.rowid",
    )
    .fetch_all(database(fleet))
    .await?)
}

/// The runs of the merge pool's requests with this status, in the order they were made or,
/// once a machine took them, placed.
async fn runs(fleet: &Fleet, status: &str) -> Result<Vec<i64>> {
    Ok(sqlx::query_scalar(
        "SELECT r.target_run_id FROM workload_intents i JOIN runners r ON r.id=i.workload_id
           LEFT JOIN workload_placements p ON p.workload_id=r.id
          WHERE i.pool_id='pool-first' AND i.status=? ORDER BY p.rowid,i.created_at,i.rowid",
    )
    .bind(status)
    .fetch_all(database(fleet))
    .await?)
}

/// The batch: ordinary requests wait longer than the merge's three jobs, and three places
/// come free one after the other before the next pass. All go to the merge. A pool without
/// the setting keeps one request open for its runs.
#[tokio::test]
async fn places_that_come_free_before_the_next_pass_all_go_to_the_merge() -> Result<()> {
    for first in [true, false] {
        let (fleet, runners) = full_machine(first, 3, 5).await?;
        merge_run(&fleet, 300, 3, 1).await?;
        fleet.pass().await?;
        let open = if first { 3 } else { 1 };
        assert_eq!(both(&fleet).await?, [(3, 3), (0, open)], "first: {first}");
        for (runner, job) in runners.iter().zip(1..) {
            ends(&fleet, runner, job).await?;
        }
        let [ordinary, merges] = both(&fleet).await?;
        if first {
            assert_eq!((ordinary, merges), ((3, 3), (3, 0)), "no pass, no round");
        } else {
            assert!(merges.0 <= 1, "one request, one place: {merges:?}");
        }
        fleet.finish().await?;
    }
    Ok(())
}

/// Two runs wait: the older one gets all its runners first.
#[tokio::test]
async fn the_older_run_gets_its_runners_first() -> Result<()> {
    let (fleet, runners) = full_machine(true, 0, 5).await?;
    merge_run(&fleet, 301, 2, 1).await?;
    merge_run(&fleet, 300, 2, 9).await?;
    fleet.pass().await?;
    assert_eq!(runs(&fleet, "queued").await?, [300, 300, 301, 301]);
    for (runner, job) in runners.iter().zip(1..) {
        ends(&fleet, runner, job).await?;
    }
    assert_eq!(runs(&fleet, "admitted").await?, [300, 300, 301]);
    fleet.finish().await
}

/// An older run comes later. Its request goes before those of the younger run, which are
/// withdrawn for it and made again at once, in a pass as in a round.
#[tokio::test]
async fn requests_withdrawn_for_an_older_run_are_made_again_at_once() -> Result<()> {
    for early in [false, true] {
        let (fleet, _runners) = full_machine(true, 0, 5).await?;
        merge_run(&fleet, 301, 2, 1).await?;
        fleet.pass().await?;
        assert_eq!(runs(&fleet, "queued").await?, [301, 301]);
        merge_run(&fleet, 300, 1, 9).await?;
        if early {
            round(&fleet).await?;
        } else {
            fleet.pass().await?;
        }
        assert_eq!(
            runs(&fleet, "queued").await?,
            [300, 301, 301],
            "early: {early}"
        );
        assert_eq!(runs(&fleet, "cancelled").await?, [301, 301], "each once");
        fleet.pass().await?;
        assert_eq!(
            runs(&fleet, "cancelled").await?,
            [301, 301],
            "and never again"
        );
        fleet.finish().await?;
    }
    Ok(())
}

/// One of three jobs is cancelled while the requests wait. The run gets two runners, the
/// third request goes, and its place is the ordinary pool's.
#[tokio::test]
async fn a_cancelled_jobs_request_starts_no_runner() -> Result<()> {
    let (fleet, runners) = full_machine(true, 1, 5).await?;
    merge_run(&fleet, 300, 3, 1).await?;
    fleet.pass().await?;
    assert_eq!(both(&fleet).await?, [(3, 1), (0, 3)], "the setup");
    sql(
        database(&fleet),
        "UPDATE workflow_jobs SET status='completed',conclusion='cancelled' WHERE id=3002",
    )
    .await?;
    for (runner, job) in runners.iter().zip(1..) {
        ends(&fleet, runner, job).await?;
    }
    assert_eq!(both(&fleet).await?, [(4, 0), (2, 0)]);
    fleet.finish().await
}

/// The pool never has more requests open than places, so none waits that it could not use.
#[tokio::test]
async fn no_more_requests_wait_than_the_pool_has_places() -> Result<()> {
    let (fleet, runners) = full_machine(true, 1, 2).await?;
    merge_run(&fleet, 300, 4, 1).await?;
    for _ in 0..2 {
        fleet.pass().await?;
        assert_eq!(both(&fleet).await?, [(3, 1), (0, 2)]);
    }
    for (runner, job) in runners.iter().zip(1..) {
        ends(&fleet, runner, job).await?;
    }
    assert_eq!(both(&fleet).await?, [(4, 0), (2, 0)]);
    fleet.finish().await
}

/// A pool with two platforms has one request open on each, as without the setting: with more,
/// a younger run for one could fill the pool before an older one for the other.
#[tokio::test]
async fn a_pool_with_two_platforms_has_one_request_on_each() -> Result<()> {
    for first in [false, true] {
        let (fleet, _runners) = full_machine(first, 0, 4).await?;
        add_arm64(&fleet).await?;
        for (id, jobs, minutes, platform) in [(301, 4, 1, "arm64"), (300, 3, 9, "x64")] {
            let label = format!("first--run-{id}\",\"{platform}");
            let jobs: String = (0..jobs)
                .map(|index| job(id * 10 + index, id, minutes, &label))
                .collect();
            let run = run(id, "merge_group", "gh-readonly-queue/main/pr-1");
            sql(database(&fleet), &(run + &jobs)).await?;
            fleet.pass().await?;
        }
        let mut open = runs(&fleet, "queued").await?;
        open.sort_unstable();
        assert_eq!(open, [300, 301], "first: {first}");
        fleet.finish().await?;
    }
    Ok(())
}

/// The younger run is in a repository that goes first in the pool. All requests wait, and
/// still the older run gets its runners first.
#[tokio::test]
async fn a_repositorys_priority_puts_no_younger_run_first() -> Result<()> {
    let (fleet, runners) = full_machine(true, 0, 5).await?;
    of_two_repositories(&fleet).await?;
    sql(
        database(&fleet),
        "INSERT INTO runner_pool_priority_repositories (pool_id,repository_id,created_at)
           VALUES ('pool-first',11,1)",
    )
    .await?;
    merge_run(&fleet, 300, 2, 9).await?;
    merge_run(&fleet, 301, 2, 5).await?;
    sql(
        database(&fleet),
        "UPDATE workflow_runs SET repository_id=11 WHERE id=301",
    )
    .await?;
    fleet.pass().await?;
    let mut open = runs(&fleet, "queued").await?;
    open.sort_unstable();
    assert_eq!(open, [300, 300, 301, 301], "the setup");
    for (runner, job) in runners.iter().zip(1..) {
        ends(&fleet, runner, job).await?;
    }
    assert_eq!(runs(&fleet, "admitted").await?, [300, 300, 301]);
    fleet.finish().await
}

/// Run 300 waits longest and has a request for each of its jobs, run 301 after it. Then the
/// old job of run 300 is over and its other one is newer than that of run 301, which goes
/// first now, as in a pool with one request at a time. Run 302 stays the last.
#[tokio::test]
async fn a_run_whose_next_job_is_newer_goes_behind_the_other() -> Result<()> {
    for early in [false, true] {
        let (fleet, runners) = full_machine(true, 0, 5).await?;
        merge_run(&fleet, 300, 1, 9).await?;
        let label = "first--run-300";
        let next = job(3001, 300, 2, label) + &job(3002, 300, 2, label);
        sql(database(&fleet), &next).await?;
        merge_run(&fleet, 301, 1, 5).await?;
        merge_run(&fleet, 302, 1, 1).await?;
        fleet.pass().await?;
        assert_eq!(
            line(&fleet).await?,
            [Some(300), Some(300), Some(300), Some(301), Some(302)]
        );
        sql(
            database(&fleet),
            "UPDATE workflow_jobs SET status='completed',conclusion='success' WHERE id=3000",
        )
        .await?;
        if early {
            round(&fleet).await?;
        } else {
            fleet.pass().await?;
        }
        let sorted = [Some(301), Some(300), Some(300), Some(302)];
        assert_eq!(line(&fleet).await?, sorted, "early: {early}");
        let made = "SELECT COUNT(*) FROM workload_intents WHERE pool_id='pool-first'";
        let before: i64 = sqlx::query_scalar(made).fetch_one(database(&fleet)).await?;
        fleet.pass().await?;
        round(&fleet).await?;
        assert_eq!(line(&fleet).await?, sorted, "it stays so");
        let after: i64 = sqlx::query_scalar(made).fetch_one(database(&fleet)).await?;
        assert_eq!(after, before, "none is made again");
        ends(&fleet, &runners[0], 1).await?;
        assert_eq!(placed(&fleet).await?, [Some(301)]);
        fleet.finish().await?;
    }
    Ok(())
}

/// Both platforms can run the jobs, so one request waits at a time, as without the setting:
/// a request ties its job to a platform, and the other may have a place first.
#[tokio::test]
async fn a_run_for_any_platform_has_one_request_at_a_time() -> Result<()> {
    for first in [false, true] {
        let (fleet, runners) = full_machine(first, 0, 5).await?;
        add_arm64(&fleet).await?;
        merge_run(&fleet, 300, 4, 1).await?;
        for _ in 0..2 {
            fleet.pass().await?;
            assert_eq!(both(&fleet).await?, [(3, 0), (0, 1)], "first: {first}");
        }
        ends(&fleet, &runners[0], 1).await?;
        fleet.pass().await?;
        assert_eq!(both(&fleet).await?, [(3, 0), (1, 1)], "first: {first}");
        fleet.finish().await?;
    }
    Ok(())
}

/// A plain job behind a run with two jobs, and a younger run behind it. A machine that may
/// not serve the run would take the plain job's request first, so that job and the younger
/// run are asked for when no more than one request of the older run waits.
#[tokio::test]
async fn a_plain_job_and_the_run_behind_it_keep_their_turns() -> Result<()> {
    for repositories in [false, true] {
        let (fleet, runners) = full_machine(true, 0, 5).await?;
        if repositories {
            of_two_repositories(&fleet).await?;
        }
        for (id, jobs, minutes) in [(300, 2, 8), (301, 1, 2)] {
            let label = format!("first--run-{id}");
            let jobs: String = (0..jobs)
                .map(|index| job(id * 10 + index, id, minutes, &label))
                .collect();
            sql(
                database(&fleet),
                &(run(id, "pull_request", "topic") + &jobs),
            )
            .await?;
        }
        plain_job(&fleet, 400, 5, "first").await?;
        let all = [Some(300), Some(300), None, Some(301)];
        for _ in 0..2 {
            fleet.pass().await?;
            round(&fleet).await?;
            assert_eq!(
                line(&fleet).await?,
                all[..2],
                "repositories: {repositories}"
            );
        }
        for (runner, job) in runners.iter().zip(1..) {
            ends(&fleet, runner, job).await?;
        }
        fleet.pass().await?;
        assert_eq!(
            placed(&fleet).await?,
            all[..3],
            "repositories: {repositories}"
        );
        assert_eq!(
            line(&fleet).await?,
            all[3..],
            "repositories: {repositories}"
        );
        fleet.finish().await?;
    }
    Ok(())
}

/// Two plain jobs that have waited over ten minutes come before a younger run with three
/// jobs, and after an older run. The second one has no request while the older run waits,
/// and the younger run doesn't get in line before it.
#[tokio::test]
async fn a_younger_run_gets_in_line_behind_every_older_plain_job() -> Result<()> {
    for first in [false, true] {
        let (fleet, runners) = full_machine(first, 0, 5).await?;
        merge_run(&fleet, 300, 1, 13).await?;
        plain_job(&fleet, 400, 12, "first").await?;
        plain_job(&fleet, 401, 11, "first").await?;
        merge_run(&fleet, 301, 3, 2).await?;
        fleet.pass().await?;
        round(&fleet).await?;
        assert_eq!(line(&fleet).await?, [Some(300), None], "first: {first}");
        for (runner, job) in runners.iter().zip(1..) {
            ends(&fleet, runner, job).await?;
            fleet.pass().await?;
        }
        assert_eq!(
            placed(&fleet).await?,
            [Some(300), None, None],
            "first: {first}"
        );
        fleet.finish().await?;
    }
    Ok(())
}

/// A run has a request for each of its jobs when a plain job has waited over ten minutes and
/// comes before it. That job waits behind one of them, as with one request at a time.
#[tokio::test]
async fn a_plain_job_that_waited_long_goes_behind_one_request() -> Result<()> {
    for first in [false, true] {
        let (fleet, runners) = full_machine(first, 0, 5).await?;
        merge_run(&fleet, 301, 3, 2).await?;
        fleet.pass().await?;
        plain_job(&fleet, 400, 11, "first").await?;
        fleet.pass().await?;
        assert_eq!(line(&fleet).await?, [Some(301), None], "first: {first}");
        let made = "SELECT COUNT(*) FROM workload_intents WHERE pool_id='pool-first'";
        let before: i64 = sqlx::query_scalar(made).fetch_one(database(&fleet)).await?;
        for _ in 0..2 {
            round(&fleet).await?;
            fleet.pass().await?;
        }
        assert_eq!(line(&fleet).await?, [Some(301), None], "first: {first}");
        let after: i64 = sqlx::query_scalar(made).fetch_one(database(&fleet)).await?;
        assert_eq!(after, before, "none is made again");
        for (runner, job) in runners.iter().zip(1..).take(2) {
            ends(&fleet, runner, job).await?;
        }
        assert_eq!(placed(&fleet).await?, [Some(301), None], "first: {first}");
        fleet.pass().await?;
        let open = if first { 2 } else { 1 };
        assert_eq!(both(&fleet).await?[1], (2, open), "first: {first}");
        fleet.finish().await?;
    }
    Ok(())
}

/// One plain job has waited over ten minutes and has its request. The younger run behind it
/// has none, so a second plain job that passes ten minutes goes before the run too.
#[tokio::test]
async fn a_plain_job_that_passes_ten_minutes_goes_before_a_younger_run() -> Result<()> {
    for first in [false, true] {
        let (fleet, runners) = full_machine(first, 0, 5).await?;
        plain_job(&fleet, 400, 11, "first").await?;
        plain_job(&fleet, 401, 9, "first").await?;
        merge_run(&fleet, 301, 2, 2).await?;
        fleet.pass().await?;
        round(&fleet).await?;
        assert_eq!(line(&fleet).await?, [None], "first: {first}");
        sql(
            database(&fleet),
            "UPDATE workflow_jobs SET created_at=created_at-120000 WHERE id=4010",
        )
        .await?;
        for (runner, job) in runners.iter().zip(1..).take(2) {
            fleet.pass().await?;
            ends(&fleet, runner, job).await?;
        }
        assert_eq!(placed(&fleet).await?, [None, None], "first: {first}");
        fleet.finish().await?;
    }
    Ok(())
}

/// A plain job of one repository, and behind it a run of another that goes first in the pool.
/// A machine would take all requests of that run before the plain one, so none is made.
#[tokio::test]
async fn a_run_of_a_priority_repository_waits_behind_an_older_plain_job() -> Result<()> {
    for first in [false, true] {
        let (fleet, runners) = full_machine(first, 0, 5).await?;
        of_two_repositories(&fleet).await?;
        plain_job(&fleet, 400, 5, "first").await?;
        let label = "first--run-301";
        let jobs = run(301, "pull_request", "topic")
            + &job(3010, 301, 2, label)
            + &job(3011, 301, 2, label);
        sql(database(&fleet), &jobs).await?;
        sql(
            database(&fleet),
            "UPDATE workflow_runs SET repository_id=11 WHERE id=301;
             INSERT INTO runner_pool_priority_repositories (pool_id,repository_id,created_at)
               VALUES ('pool-first',11,1)",
        )
        .await?;
        fleet.pass().await?;
        round(&fleet).await?;
        assert_eq!(line(&fleet).await?, [None], "first: {first}");
        ends(&fleet, &runners[0], 1).await?;
        assert_eq!(placed(&fleet).await?, [None], "first: {first}");
        fleet.finish().await?;
    }
    Ok(())
}

/// An older run comes while a younger one has two requests, and a plain job waits behind both.
/// The younger run's requests are withdrawn and made again. The plain job never gets in line
/// in between.
#[tokio::test]
async fn no_plain_job_gets_in_line_while_requests_are_made_again() -> Result<()> {
    for early in [false, true] {
        let (fleet, _runners) = full_machine(true, 0, 5).await?;
        merge_run(&fleet, 301, 2, 2).await?;
        plain_job(&fleet, 400, 1, "first").await?;
        fleet.pass().await?;
        assert_eq!(line(&fleet).await?, [Some(301), Some(301)], "the setup");
        merge_run(&fleet, 300, 1, 9).await?;
        if early {
            round(&fleet).await?;
        } else {
            fleet.pass().await?;
        }
        assert_eq!(
            line(&fleet).await?,
            [Some(300), Some(301), Some(301)],
            "early: {early}"
        );
        let plain: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM runners WHERE pool_id='pool-first' AND target_run_id IS NULL",
        )
        .fetch_one(database(&fleet))
        .await?;
        assert_eq!(plain, 0, "early: {early}");
        fleet.finish().await?;
    }
    Ok(())
}

/// A pool that also starts runners on the built-in host, here for macOS, has one request
/// open. The same pool on machines only has one for each job.
#[tokio::test]
async fn a_pool_that_uses_the_built_in_host_has_one_request_at_a_time() -> Result<()> {
    for (placement, open) in [("machines_first", 1), ("machines", 3)] {
        let (fleet, _runners) = full_machine(true, 0, 5).await?;
        sql(
            database(&fleet),
            &format!(
                "UPDATE runner_pools SET providers='[\"tart\"]',tart_image='base' WHERE id='pool-first';
                 UPDATE pool_execution_profiles SET placement='{placement}' WHERE pool_id='pool-first'"
            ),
        )
        .await?;
        merge_run(&fleet, 300, 3, 1).await?;
        for _ in 0..2 {
            fleet.pass().await?;
            assert_eq!(both(&fleet).await?[1], (0, open), "{placement}");
        }
        fleet.finish().await?;
    }
    Ok(())
}

/// How long the pass takes that asks for the jobs of merge runs, and the next one, while no
/// machine has room and sixty ordinary jobs wait: `cargo test -- --ignored --nocapture
/// pass_time`.
#[tokio::test]
#[ignore = "a measurement"]
async fn pass_time_with_many_open_requests() -> Result<()> {
    for (first, places) in [(false, 10), (true, 1), (true, 5), (true, 10), (true, 20)] {
        let (fleet, _runners) = full_machine(first, 60, places).await?;
        // In steps, or one pass would make all sixty ordinary requests.
        for most in [23, 43, 63] {
            let most = format!("UPDATE runner_pools SET max_count={most} WHERE id='pool-gh'");
            sql(database(&fleet), &most).await?;
            fleet.pass().await?;
        }
        for id in 300..303 {
            merge_run(&fleet, id, 8, 305 - id).await?;
        }
        for pass in 1..=2 {
            fleet.fresh().await?;
            let started = std::time::Instant::now();
            fleet.pass().await?;
            println!(
                "first: {first}, {places} places, pass {pass}: {:?}, {:?}",
                started.elapsed(),
                both(&fleet).await?
            );
        }
        fleet.finish().await?;
    }
    Ok(())
}
