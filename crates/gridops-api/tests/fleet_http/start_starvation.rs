//! Start commands starving behind slow prepares (#318), against the API
//! binary and the real agent, whose runtime is the stand-in `FakeDocker`.
//! The test plays the reconciler: it submits runners, runs admission, and
//! starts each runner as soon as its environment is prepared, as the
//! reconciler's start worker now does (design item 2).
//!
//! The motivating case, from a copy of the production database on 2026-12-10: on the lossy host
//! every prepare pulled the runner image over a slow link and took 9 to 56 s.
//! The agent runs one command at a time and took the oldest first, so a
//! start (allowed 30 s) waited behind the prepares queued before it and was
//! cancelled undelivered: 7 of 9 starts in one burst, 39 in all. Each retry
//! queued another prepare ahead of the next start.

use std::{
    sync::{Arc, atomic::Ordering},
    time::Instant,
};

use gridops_core::fleet::{
    FleetService, Principal, SubmitIntent, WorkloadKind,
    ids::{Generation, PlacementId, WorkloadId},
};

use super::{
    placement::{
        FakeDocker, Machine, active_machine, eventually, issue_start, placement_state, seed_pool,
    },
    *,
};

/// What the harness allows each start, as the reconciler allows 30 s: the
/// delivery margin (5 s) plus a 2 s window to deliver it in.
const START_ALLOWED_MS: i64 = 7_000;
/// Each prepare takes longer than a start is allowed, as the lossy host's did.
const PREPARE_TAKES_MS: u64 = 7_500;

fn put_budget(f: &Fixture, host: &str) -> reqwest::RequestBuilder {
    f.client
        .put(f.url(&format!("/hosts/{host}/budget")))
        .header(header::COOKIE, &f.cookie)
        .header(header::ORIGIN, &f.origin)
}

/// One more runner of the pool on `machine`'s platform, submitted as the
/// reconciler submits it; admission places it later.
async fn submit(f: &Fixture, machine: &Machine, workload: Uuid) -> Result<()> {
    sqlx::query(
        "INSERT INTO runners (id,pool_id,name,provider,ci_platform,os,architecture,status,ephemeral,configuration_version,created_at,updated_at)
         VALUES (?,'fleet-pool','fleet-runner','docker','github','linux','ARM64','starting',1,1,1,1)",
    )
    .bind(workload.to_string())
    .execute(&f.database)
    .await?;
    sqlx::query(
        "UPDATE runner_pools SET max_count=(SELECT COUNT(*) FROM runners WHERE pool_id='fleet-pool')
          WHERE id='fleet-pool'",
    )
    .execute(&f.database)
    .await?;
    FleetService::new(f.database.clone())
        .submit_intent(
            &Principal::Reconciler,
            SubmitIntent {
                idempotency_key: format!("runner:{workload}"),
                pool_id: "fleet-pool".into(),
                profile_id: machine.profile_id.parse()?,
                target_id: machine.target.parse()?,
                workload_id: WorkloadId::try_new(workload)?,
                generation: Generation::new(1)?,
                kind: WorkloadKind::CiRunner,
                agent_run_id: None,
                expected_profile_revision: Some(1),
            },
        )
        .await?;
    Ok(())
}

/// Admission over whatever waits, as a reconciler pass runs it.
async fn admit(f: &Fixture) -> Result<()> {
    FleetService::new(f.database.clone())
        .admit_queued(&Principal::Reconciler, 10)
        .await?;
    Ok(())
}

async fn placement_of(f: &Fixture, workload: Uuid) -> Result<Option<PlacementId>> {
    Ok(
        sqlx::query_scalar::<_, String>("SELECT id FROM workload_placements WHERE workload_id=?")
            .bind(workload.to_string())
            .fetch_optional(&f.database)
            .await?
            .map(|id| id.parse())
            .transpose()?,
    )
}

/// The runner's intent: its status and why it waits, if it does.
async fn intent(f: &Fixture, workload: Uuid) -> Result<(String, Option<String>)> {
    Ok(
        sqlx::query_as("SELECT status,reason_code FROM workload_intents WHERE workload_id=?")
            .bind(workload.to_string())
            .fetch_one(&f.database)
            .await?,
    )
}

async fn stop(machine: Machine) -> Result<()> {
    let Machine { stop, running, .. } = machine;
    let _ = stop.send(());
    running.await??;
    Ok(())
}

/// Design item 3 / AC3: a machine is set to hold at most two prepared but
/// unstarted runners, through its budget. Of three runners submitted for it
/// while its prepares can't finish, two are placed and the third waits,
/// saying why, however often admission runs. Once a prepare finishes and its
/// runner is started, the third is placed and prepared: it was never lost.
#[tokio::test]
async fn a_machine_takes_no_more_unstarted_prepares_than_its_cap_and_the_next_runner_waits()
-> Result<()> {
    let f = Fixture::new().await?;
    seed_pool(&f).await?;
    let runtime = Arc::new(FakeDocker::default());
    runtime.hold_prepare.store(true, Ordering::SeqCst);
    let machine = active_machine(&f, &f.origin, Arc::clone(&runtime)).await?;
    let host = machine.host.to_string();

    let set = put_budget(&f, &host)
        .json(&json!({"maxPendingPrepares": 2}))
        .send()
        .await?;
    let status = set.status();
    let body: Value = set.json().await?;
    assert_eq!(
        status,
        StatusCode::OK,
        "the machine's prepare cap is set with its budget: {body}"
    );
    assert_eq!(body["budget"]["maxPendingPrepares"], 2, "{body}");
    let refused = put_budget(&f, &host)
        .json(&json!({"maxPendingPrepares": 0}))
        .send()
        .await?;
    assert_eq!(
        refused.status(),
        StatusCode::BAD_REQUEST,
        "a cap of 0 would let the machine take no work"
    );

    let runners = [Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4()];
    for runner in runners {
        submit(&f, &machine, runner).await?;
        admit(&f).await?;
    }
    let first = placement_of(&f, runners[0])
        .await?
        .context("the first runner was placed")?;
    placement_of(&f, runners[1])
        .await?
        .context("the second runner was placed")?;
    for _ in 0..3 {
        assert_eq!(
            placement_of(&f, runners[2]).await?,
            None,
            "the third waits while two prepare"
        );
        assert_eq!(
            intent(&f, runners[2]).await?,
            (
                "queued".to_owned(),
                Some("machines_busy_preparing".to_owned())
            )
        );
        admit(&f).await?;
    }

    runtime.hold_prepare.store(false, Ordering::SeqCst);
    eventually("the first prepare to finish", || async {
        Ok((placement_state(&f, first).await? == "registering").then_some(()))
    })
    .await?;
    issue_start(&f, first, runners[0], 30_000).await?;
    let third = eventually("the third runner to be placed", || async {
        admit(&f).await?;
        placement_of(&f, runners[2]).await
    })
    .await?;
    eventually("the third runner's prepare", || async {
        Ok((placement_state(&f, third).await? == "registering").then_some(()))
    })
    .await?;
    stop(machine).await
}

/// Design items 1 to 3 / AC5, the lossy-host scenario end to end: three runners for
/// one machine whose every prepare takes longer than a start is allowed.
/// Every start is delivered, none expires undelivered, and every runner
/// runs. Through the agent's own polls, each start is the next command the
/// agent gets after its runner's prepare. Before #318 the second runner's
/// prepare, queued first, went out ahead of the first runner's start, which
/// expired while it ran.
#[tokio::test]
async fn on_a_machine_whose_prepares_outlast_a_start_every_start_is_delivered() -> Result<()> {
    let f = Fixture::new().await?;
    seed_pool(&f).await?;
    let runtime = Arc::new(FakeDocker::default());
    runtime
        .prepare_millis
        .store(PREPARE_TAKES_MS, Ordering::SeqCst);
    let machine = active_machine(&f, &f.origin, Arc::clone(&runtime)).await?;
    let host = machine.host.to_string();
    let runners = [Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4()];
    for runner in runners {
        submit(&f, &machine, runner).await?;
    }

    // The reconciler: admission runs, and each runner is started as soon as
    // its environment is prepared, until every runner runs or failed.
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        admit(&f).await?;
        let prepared: Vec<(String, String)> = sqlx::query_as(
            "SELECT id,workload_id FROM workload_placements WHERE host_id=? AND state='registering'",
        )
        .bind(&host)
        .fetch_all(&f.database)
        .await?;
        for (placement, workload) in prepared {
            issue_start(&f, placement.parse()?, workload.parse()?, START_ALLOWED_MS).await?;
        }
        let mut states = Vec::new();
        for runner in runners {
            states.push(match placement_of(&f, runner).await? {
                Some(placement) => placement_state(&f, placement).await?,
                None => "queued".to_owned(),
            });
        }
        if states
            .iter()
            .all(|state| matches!(state.as_str(), "running" | "failed" | "uncertain"))
        {
            break;
        }
        if Instant::now() > deadline {
            bail!("the runners never settled: {states:?}");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    let expired: Vec<(String, String)> = sqlx::query_as(
        "SELECT kind,COALESCE(placement_id,'') FROM host_commands
          WHERE host_id=? AND state='cancelled' AND attempt_count=0 ORDER BY cursor",
    )
    .bind(&host)
    .fetch_all(&f.database)
    .await?;
    let operations = runtime
        .operations
        .lock()
        .map_err(|_| anyhow::anyhow!("poisoned"))?
        .clone();
    assert!(
        expired.is_empty(),
        "commands expired undelivered: {expired:?}; the agent ran {operations:?}"
    );
    let starts: Vec<(String, i64)> = sqlx::query_as(
        "SELECT state,attempt_count FROM host_commands
          WHERE host_id=? AND kind='start_runner' ORDER BY cursor",
    )
    .bind(&host)
    .fetch_all(&f.database)
    .await?;
    assert_eq!(starts.len(), 3, "one start per runner: {starts:?}");
    assert!(
        starts
            .iter()
            .all(|(state, attempts)| state == "succeeded" && *attempts >= 1),
        "every start was delivered and ran: {starts:?}"
    );
    for runner in runners {
        let placement = placement_of(&f, runner)
            .await?
            .context("every runner was placed")?;
        assert_eq!(placement_state(&f, placement).await?, "running");
    }
    assert_eq!(
        operations,
        [
            "prepare_environment",
            "start_runner",
            "prepare_environment",
            "start_runner",
            "prepare_environment",
            "start_runner",
        ],
        "each start is the agent's next command after its prepare"
    );
    stop(machine).await
}
