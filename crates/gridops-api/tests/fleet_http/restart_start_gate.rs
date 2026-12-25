//! #493: a runner start that `GridOps`'s own restart broke off is not the
//! machine's failure.
//!
//! On 2026-12-25 a deploy stopped the API with one prepare and two starts on
//! their way to a machine. They were sealed to the session the machine had
//! before the restart, so they failed as `agent_session_lost` once it was back
//! with a new one. Three failures closed its start gate, and the only machine
//! of its pool took no runner for 15 minutes.

use secrecy::ExposeSecret;
use std::sync::Arc;

use gridops_core::fleet::{
    FleetService, Principal,
    ids::PlacementId,
    retry::{self, RetryOutcome},
};

use super::{
    placement::{
        FakeDocker, active_machine, admitted_placement, issue_start, placement_state,
        prepared_placement, seed_pool,
    },
    recovery::{agent_session, within},
    *,
};

async fn failure(f: &Fixture, placement: PlacementId) -> Result<Value> {
    let detail: String = sqlx::query_scalar(
        "SELECT detail_json FROM fleet_events WHERE placement_id=? AND kind='placement_failed'",
    )
    .bind(placement.to_string())
    .fetch_one(&f.database)
    .await?;
    Ok(serde_json::from_str(&detail)?)
}

async fn start_gate(f: &Fixture, host: &str) -> Result<Value> {
    let read: Value = f
        .client
        .get(f.url(&format!("/hosts/{host}")))
        .header(header::COOKIE, &f.cookie)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    Ok(read["item"]["startGate"].clone())
}

/// Moves the start and last contact of open sessions ten minutes back: of all, as
/// after a long outage, or only of `host`, which then fell silent before it.
async fn last_heard_ten_minutes_ago(f: &Fixture, host: Option<&str>) -> Result<()> {
    sqlx::query(
        "UPDATE fleet_observation_sessions SET created_at=created_at-600000,last_seen_at=last_seen_at-600000
          WHERE ended_at IS NULL AND (?1 IS NULL OR host_id=?1)",
    )
    .bind(host)
    .execute(&f.database)
    .await?;
    Ok(())
}

async fn all_failed(f: &Fixture, placements: &[PlacementId]) -> Result<()> {
    within("the starts to fail", || async {
        for placement in placements {
            if placement_state(f, *placement).await? != "failed" {
                return Ok(None);
            }
        }
        Ok(Some(()))
    })
    .await
}

/// A machine that had fallen silent before the API stopped, while another was
/// still in contact, isn't excused by the restart: it is set aside.
#[tokio::test]
async fn a_machine_that_was_silent_before_the_restart_is_still_set_aside() -> Result<()> {
    let mut f = Fixture::new().await?;
    seed_pool(&f).await?;
    let silent = active_machine(&f, &f.origin, Arc::new(FakeDocker::default())).await?;
    let host = silent.host.to_string();
    let runners = [Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4()];
    let mut placements = Vec::new();
    for runner in runners {
        placements.push(prepared_placement(&f, &silent, runner).await?);
    }
    let _other = active_machine(&f, &f.origin, Arc::new(FakeDocker::default())).await?;

    f.stop()?;
    for (placement, runner) in placements.iter().zip(runners) {
        issue_start(&f, *placement, runner, 30_000).await?;
    }
    last_heard_ten_minutes_ago(&f, Some(&host)).await?;
    f.start_again().await?;

    all_failed(&f, &placements).await?;
    for placement in placements {
        let failure = failure(&f, placement).await?;
        assert_eq!(failure["reason"], "agent_session_lost", "{failure}");
        assert_eq!(failure["server_restarted"], Value::Null, "{failure}");
    }
    assert_eq!(start_gate(&f, &host).await?["failures"], 3);
    Ok(())
}

/// A prepare and a start that were never delivered, and a start whose
/// delivery the stop cut off, all fail when the API is back. The machine
/// keeps taking runners, and each start is retried there. Three starts the
/// machine loses by itself afterwards still set it aside.
#[tokio::test]
async fn starts_broken_off_by_a_restart_leave_the_machine_in_use_and_its_own_failures_do_not()
-> Result<()> {
    let mut f = Fixture::new().await?;
    seed_pool(&f).await?;
    let machine = active_machine(&f, &f.origin, Arc::new(FakeDocker::default())).await?;
    let host = machine.host.to_string();
    sqlx::query(
        "UPDATE host_resource_domains SET cpu_millis=16000,memory_mib=65536,revision=revision+1
          WHERE host_id=? AND parent_domain_id IS NULL",
    )
    .bind(&host)
    .execute(&f.database)
    .await?;
    let runners = [Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4()];
    let queued = prepared_placement(&f, &machine, runners[0]).await?;
    let cut_off = prepared_placement(&f, &machine, runners[1]).await?;
    let before = agent_session(&f, &host).await?.context("agent session")?;

    f.stop()?;
    issue_start(&f, queued, runners[0], 30_000).await?;
    issue_start(&f, cut_off, runners[1], 30_000).await?;
    sqlx::query(
        "INSERT INTO host_command_attempts (command_id,attempt,state,recorded_at)
         SELECT id,1,'delivered',? FROM host_commands WHERE placement_id=? AND kind='start_runner'",
    )
    .bind(gridops_core::now_millis())
    .bind(cut_off.to_string())
    .execute(&f.database)
    .await?;
    sqlx::query(
        "UPDATE host_commands SET state='delivered',attempt_count=1
          WHERE placement_id=? AND kind='start_runner'",
    )
    .bind(cut_off.to_string())
    .execute(&f.database)
    .await?;
    let unprepared = admitted_placement(&f, &machine, runners[2]).await?;
    last_heard_ten_minutes_ago(&f, None).await?;
    f.start_again().await?;

    let broken = [queued, cut_off, unprepared];
    all_failed(&f, &broken).await?;
    let after = agent_session(&f, &host).await?.context("agent session")?;
    assert_ne!(before, after, "the restart gave the machine a new session");
    for placement in broken {
        let failure = failure(&f, placement).await?;
        assert_eq!(failure["reason"], "agent_session_lost", "{failure}");
        assert_eq!(failure["server_restarted"], true, "{failure}");
    }
    assert_eq!(start_gate(&f, &host).await?, Value::Null);

    // Each is retried, and the machine takes the replacements at once.
    let mut replacements = Vec::new();
    for placement in broken {
        let RetryOutcome::Retried(retried) =
            retry::retry_failed_start(&f.database, placement).await?
        else {
            bail!("a start broken off by a restart must be retried");
        };
        replacements.push(retried.runner_id);
    }
    sqlx::query("UPDATE runner_pools SET max_count=max_count+3 WHERE id='fleet-pool'")
        .execute(&f.database)
        .await?;
    within("the replacements to be placed", || async {
        FleetService::new(f.database.clone())
            .admit_queued(&Principal::Reconciler, 10)
            .await?;
        for runner in &replacements {
            let placed: Option<String> =
                sqlx::query_scalar("SELECT host_id FROM workload_placements WHERE workload_id=?")
                    .bind(runner)
                    .fetch_optional(&f.database)
                    .await?;
            if placed.as_deref() != Some(host.as_str()) {
                return Ok(None);
            }
        }
        Ok(Some(()))
    })
    .await?;

    // The machine's own fault: its agent dies and comes back without a
    // restart of the API, three starts long.
    let runners = [Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4()];
    let mut lost = Vec::new();
    for runner in runners {
        lost.push(prepared_placement(&f, &machine, runner).await?);
    }
    machine.running.abort();
    for (placement, runner) in lost.iter().zip(runners) {
        issue_start(&f, *placement, runner, 30_000).await?;
    }
    sqlx::query("UPDATE fleet_hosts SET agent_session_id=? WHERE id=?")
        .bind(Uuid::new_v4().to_string())
        .bind(&host)
        .execute(&f.database)
        .await?;
    let identity = machine.journal.identity().await?.context("identity")?;
    inventory::agent_post(
        &f,
        &host,
        identity.credential.expose_secret(),
        "commands/poll",
    )
    .json(&json!({"authority_session_id":Uuid::new_v4(),"wait_ms":0,"limit":1}))
    .send()
    .await?;
    for placement in lost {
        let failure = failure(&f, placement).await?;
        assert_eq!(failure["reason"], "agent_session_lost", "{failure}");
        assert_eq!(failure["server_restarted"], Value::Null, "{failure}");
    }
    assert_eq!(start_gate(&f, &host).await?["failures"], 3);
    Ok(())
}
