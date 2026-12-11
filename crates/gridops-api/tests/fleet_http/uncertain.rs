//! #316: an uncertain placement no longer deadlocks its machine.
//!
//! On 2026-12-10 a placement's cleanup on the lossy host was cut short by a planned agent
//! restart, so the placement became `uncertain`. The machine then lost its
//! work authority for as long as the placement stayed uncertain, and without
//! authority the cleanup that would have settled it was never issued: the lossy host took
//! no work for 80 minutes. Now the machine keeps its work authority, so the
//! cleanup reaches the agent, and only the agent's proof that the runner is
//! gone (`Cleaned`) settles the placement. Until then the machine takes no
//! new work, and fleet health names the placement.
//!
//! #331: a placement whose start was never confirmed has no runtime object
//! the server knows, so its cleanup is addressed by placement, and the agent
//! finds what its journal binds to the placement.
//!
//! The agent and the API are real; only the container runtime is a stand-in.

use std::sync::{Arc, atomic::Ordering};

use gridops_core::fleet::{
    FleetService, Principal,
    ids::PlacementId,
    protocol::agent::{AgentOperation, LocalResourceIdentity},
    retry::{self, RetryOutcome},
    targets,
};
use gridops_host_agent::{helper::StartRemains, supervisor::Stop};
use secrecy::ExposeSecret as _;

use super::{
    placement::{
        FakeDocker, Machine, active_machine, eventually, issue, issue_start, placement_state,
        prepared_placement, run, seed_pool, supervisor,
    },
    recovery::{Proxy, agent_session, within},
    *,
};

/// What `FakeDocker` names every runner it starts.
fn container() -> Result<LocalResourceIdentity> {
    Ok(LocalResourceIdentity::Docker {
        object_id: gridops_core::fleet::ids::UpstreamText::new("fake-container")?,
    })
}

fn cleanup() -> Result<AgentOperation> {
    Ok(AgentOperation::Cleanup {
        expected_resource: container()?,
    })
}

/// A runner of the pool started on `machine`; its placement is `running`.
async fn running_placement(f: &Fixture, machine: &Machine) -> Result<PlacementId> {
    let workload = Uuid::new_v4();
    let placement_id = prepared_placement(f, machine, workload).await?;
    issue_start(f, placement_id, workload, 30_000).await?;
    eventually("the runner to start", || async {
        Ok((placement_state(f, placement_id).await? == "running").then_some(()))
    })
    .await?;
    Ok(placement_id)
}

/// The machine's work authority, when it holds one now.
async fn authority(f: &Fixture, host: &str) -> Result<Option<i64>> {
    let expires: Option<i64> =
        sqlx::query_scalar("SELECT authority_expires_at FROM fleet_hosts WHERE id=?")
            .bind(host)
            .fetch_one(&f.database)
            .await?;
    Ok(expires.filter(|expires| *expires > gridops_core::now_millis()))
}

/// The agent's current session, once its complete inventory is current.
async fn reconciled_session(f: &Fixture, host: &str) -> Result<Option<String>> {
    Ok(sqlx::query_scalar(
        "SELECT agent_session_id FROM fleet_hosts
          WHERE id=? AND inventory_complete=1 AND inventory_session_id=agent_session_id",
    )
    .bind(host)
    .fetch_optional(&f.database)
    .await?
    .flatten())
}

/// The lossy-host incident: the agent stops (a planned swap) while the placement's
/// cleanup is under way, so the placement is `uncertain`, and the agent
/// comes back through `origin` with a new session. Waits until the new
/// session's complete inventory is current, then answers the machine as it
/// is now, with the new agent running.
async fn restarted_with_uncertain_placement(
    f: &Fixture,
    machine: Machine,
    placement_id: PlacementId,
    origin: &str,
    runtime: &Arc<FakeDocker>,
) -> Result<Machine> {
    let host = machine.host.to_string();
    let before = agent_session(f, &host).await?;
    let _ = machine.stop.send(());
    assert_eq!(machine.running.await??, Stop::Shutdown);
    sqlx::query("UPDATE workload_placements SET state='uncertain' WHERE id=?")
        .bind(placement_id.to_string())
        .execute(&f.database)
        .await?;
    let (stop, running) = run(supervisor(
        origin,
        machine.journal.clone(),
        Arc::clone(runtime),
    )?);
    within("the restarted agent's inventory", || async {
        Ok(reconciled_session(f, &host)
            .await?
            .filter(|session| Some(session) != before.as_ref()))
    })
    .await?;
    assert_eq!(placement_state(f, placement_id).await?, "uncertain");
    Ok(Machine {
        stop,
        running,
        ..machine
    })
}

/// The machine holds work authority although a placement on it is
/// uncertain: without it, no command could reach the agent to settle it.
async fn authority_while_uncertain(f: &Fixture, host: &str) -> Result<()> {
    eventually(
        "work authority while a placement on the machine is uncertain",
        || authority(f, host),
    )
    .await?;
    Ok(())
}

async fn allocation_states(f: &Fixture, placement: PlacementId) -> Result<Vec<String>> {
    Ok(sqlx::query_scalar(
        "SELECT DISTINCT state FROM capacity_allocations WHERE placement_id=? ORDER BY state",
    )
    .bind(placement.to_string())
    .fetch_all(&f.database)
    .await?)
}

/// The command's state and how often it was handed to the agent.
async fn command(f: &Fixture, id: &str) -> Result<(String, i64)> {
    Ok(
        sqlx::query_as("SELECT state,attempt_count FROM host_commands WHERE id=?")
            .bind(id)
            .fetch_one(&f.database)
            .await?,
    )
}

fn ran(runtime: &FakeDocker, kind: &str) -> Result<usize> {
    Ok(runtime
        .operations
        .lock()
        .map_err(|_| anyhow::anyhow!("poisoned"))?
        .iter()
        .filter(|operation| **operation == kind)
        .count())
}

/// Nothing was settled or released without the agent's proof: the
/// placement is still uncertain, nothing proves its runner gone, it still
/// holds its capacity, and it still waits to be finished.
async fn assert_unsettled(f: &Fixture, placement: PlacementId) -> Result<()> {
    assert_eq!(placement_state(f, placement).await?, "uncertain");
    let (absence, excluded, queued): (Option<i64>, Option<i64>, bool) = sqlx::query_as(
        "SELECT local_absence_proven_at,delayed_starts_excluded_at,
                EXISTS (SELECT 1 FROM placement_finish_queue q WHERE q.placement_id=p.id)
           FROM workload_placements p WHERE p.id=?",
    )
    .bind(placement.to_string())
    .fetch_one(&f.database)
    .await?;
    assert_eq!((absence, excluded), (None, None), "no absence proof");
    assert!(queued, "still on the finish queue");
    let held = allocation_states(f, placement).await?;
    assert!(
        !held.is_empty() && held.iter().all(|state| state != "released"),
        "its capacity is held: {held:?}"
    );
    Ok(())
}

/// Fleet health's `uncertain:<host>` concern names the placement and says
/// the machine takes no new work meanwhile.
async fn assert_named_in_fleet_health(
    f: &Fixture,
    host: &str,
    placement: PlacementId,
) -> Result<()> {
    let health: Value = f
        .client
        .get(f.url("/health"))
        .header(header::COOKIE, &f.cookie)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let key = format!("uncertain:{host}");
    let concern = health["concerns"]
        .as_array()
        .context("concerns")?
        .iter()
        .find(|concern| concern["key"] == key.as_str())
        .with_context(|| format!("no {key} concern: {}", health["concerns"]))?;
    let detail = concern["detail"].as_str().context("detail")?;
    assert!(
        detail.contains(&placement.to_string()),
        "the concern names the placement: {detail}"
    );
    assert!(
        detail.to_lowercase().contains("new work"),
        "the concern says new work is withheld: {detail}"
    );
    Ok(())
}

/// Brief AC1 and AC4: the cleanup of an uncertain placement is issued and
/// delivered to the restarted agent, whose `Cleaned` answer settles the
/// placement and frees its capacity, and from that moment the machine takes
/// new work again.
#[tokio::test]
async fn an_uncertain_placement_is_settled_by_the_agents_cleanup_and_the_machine_works_again()
-> Result<()> {
    let f = Fixture::new().await?;
    seed_pool(&f).await?;
    let runtime = Arc::new(FakeDocker::default());
    let machine = active_machine(&f, &f.origin, Arc::clone(&runtime)).await?;
    let host = machine.host.to_string();
    let placement_id = running_placement(&f, &machine).await?;
    let machine =
        restarted_with_uncertain_placement(&f, machine, placement_id, &f.origin, &runtime).await?;

    authority_while_uncertain(&f, &host).await?;
    // The authority lets commands through, not new work.
    assert!(
        !targets::machine_ready(&f.database, "fleet-pool", &machine.profile_id).await?,
        "a machine with an uncertain placement takes no new runner"
    );

    // The reconciler's cleanup is issued and delivered through the poll; the
    // agent runs it and answers `Cleaned`.
    let cleanup_id = issue(&f, placement_id, cleanup()?, "cleanup:316", 55_000).await?;
    eventually("the cleaned placement", || async {
        Ok((placement_state(&f, placement_id).await? == "cleaned").then_some(()))
    })
    .await?;
    let (state, delivered) = command(&f, &cleanup_id).await?;
    assert_eq!(state, "succeeded");
    assert!(delivered >= 1, "the cleanup was delivered: {delivered}");
    assert_eq!(ran(&runtime, "cleanup")?, 1, "the agent ran the cleanup");
    let absence: Option<i64> =
        sqlx::query_scalar("SELECT local_absence_proven_at FROM workload_placements WHERE id=?")
            .bind(placement_id.to_string())
            .fetch_one(&f.database)
            .await?;
    assert!(absence.is_some(), "the agent's proof is recorded");
    assert_eq!(allocation_states(&f, placement_id).await?, ["released"]);

    // Eligible again at once: a new runner is placed on the machine and
    // prepared there.
    assert!(targets::machine_ready(&f.database, "fleet-pool", &machine.profile_id).await?);
    prepared_placement(&f, &machine, Uuid::new_v4()).await?;

    let _ = machine.stop.send(());
    assert_eq!(machine.running.await??, Stop::Shutdown);
    Ok(())
}

/// Brief AC2, a cleanup the agent answers without proof: the runtime fails
/// it. Nothing is released, the placement stays uncertain, and fleet health
/// names it.
#[tokio::test]
async fn a_failed_cleanup_settles_nothing() -> Result<()> {
    let f = Fixture::new().await?;
    seed_pool(&f).await?;
    let runtime = Arc::new(FakeDocker::default());
    let machine = active_machine(&f, &f.origin, Arc::clone(&runtime)).await?;
    let host = machine.host.to_string();
    let placement_id = running_placement(&f, &machine).await?;
    let machine =
        restarted_with_uncertain_placement(&f, machine, placement_id, &f.origin, &runtime).await?;
    authority_while_uncertain(&f, &host).await?;

    runtime.fail_cleanups.store(true, Ordering::SeqCst);
    let cleanup_id = issue(&f, placement_id, cleanup()?, "cleanup:failed", 55_000).await?;
    eventually("the cleanup's answer", || async {
        let (state, _) = command(&f, &cleanup_id).await?;
        Ok((!matches!(state.as_str(), "pending" | "delivered")).then_some(state))
    })
    .await?;
    assert_eq!(ran(&runtime, "cleanup")?, 1, "the agent ran the cleanup");
    assert_unsettled(&f, placement_id).await?;
    assert_named_in_fleet_health(&f, &host, placement_id).await?;

    let _ = machine.stop.send(());
    assert_eq!(machine.running.await??, Stop::Shutdown);
    Ok(())
}

/// Brief AC2, a cleanup delivered and run whose answer never reaches the
/// API, past its deadline: nothing is released. Its answer, once it gets
/// through, is the proof, and only then is the placement settled.
#[tokio::test]
async fn an_unanswered_cleanup_settles_nothing_until_its_answer_arrives() -> Result<()> {
    let f = Fixture::new().await?;
    seed_pool(&f).await?;
    let proxy = Proxy::start(&f.origin).await?;
    let runtime = Arc::new(FakeDocker::default());
    let machine = active_machine(&f, &proxy.origin, Arc::clone(&runtime)).await?;
    let host = machine.host.to_string();
    let placement_id = running_placement(&f, &machine).await?;
    let machine =
        restarted_with_uncertain_placement(&f, machine, placement_id, &proxy.origin, &runtime)
            .await?;
    authority_while_uncertain(&f, &host).await?;

    proxy.faults.refuse_results.store(true, Ordering::SeqCst);
    let issued = tokio::time::Instant::now();
    let cleanup_id = issue(&f, placement_id, cleanup()?, "cleanup:unanswered", 7_000).await?;
    within("the agent to run the cleanup", || async {
        Ok((ran(&runtime, "cleanup")? == 1).then_some(()))
    })
    .await?;
    // Past its deadline, any poll for the machine finds the cleanup
    // delivered and unanswered.
    tokio::time::sleep_until(issued + Duration::from_millis(7_500)).await;
    let identity = machine.journal.identity().await?.context("identity")?;
    inventory::agent_post(
        &f,
        &host,
        identity.credential.expose_secret(),
        "commands/poll",
    )
    .json(&json!({"authority_session_id":Uuid::new_v4(),"wait_ms":0,"limit":1}))
    .send()
    .await?
    .error_for_status()?;
    assert_eq!(command(&f, &cleanup_id).await?.0, "uncertain");
    assert_unsettled(&f, placement_id).await?;
    assert_named_in_fleet_health(&f, &host, placement_id).await?;

    // The answer gets through: that is the proof.
    proxy.faults.refuse_results.store(false, Ordering::SeqCst);
    within("the late answer to settle the placement", || async {
        Ok((placement_state(&f, placement_id).await? == "cleaned").then_some(()))
    })
    .await?;
    assert_eq!(allocation_states(&f, placement_id).await?, ["released"]);

    let _ = machine.stop.send(());
    assert_eq!(machine.running.await??, Stop::Shutdown);
    Ok(())
}

/// Brief AC2, a cleanup that never reaches the agent (it went away right
/// after the cleanup was issued), with a day gone by since: no wait, however
/// long, settles the placement or frees its capacity.
#[tokio::test]
async fn an_undelivered_cleanup_settles_nothing_however_long_it_waits() -> Result<()> {
    let f = Fixture::new().await?;
    seed_pool(&f).await?;
    let runtime = Arc::new(FakeDocker::default());
    let machine = active_machine(&f, &f.origin, Arc::clone(&runtime)).await?;
    let host = machine.host.to_string();
    let placement_id = running_placement(&f, &machine).await?;
    let machine =
        restarted_with_uncertain_placement(&f, machine, placement_id, &f.origin, &runtime).await?;
    authority_while_uncertain(&f, &host).await?;

    machine.running.abort();
    let cleanup_id = issue(&f, placement_id, cleanup()?, "cleanup:undelivered", 3_000).await?;
    tokio::time::sleep(Duration::from_millis(3_500)).await;
    let day = 24 * 3_600_000;
    sqlx::query("UPDATE workload_placements SET updated_at=updated_at-? WHERE id=?")
        .bind(day)
        .bind(placement_id.to_string())
        .execute(&f.database)
        .await?;
    // Anything that sweeps the machine's commands: here a poll by its
    // credential, as the agent would send on coming back.
    let identity = machine.journal.identity().await?.context("identity")?;
    for _ in 0..2 {
        inventory::agent_post(
            &f,
            &host,
            identity.credential.expose_secret(),
            "commands/poll",
        )
        .json(&json!({"authority_session_id":Uuid::new_v4(),"wait_ms":0,"limit":1}))
        .send()
        .await?
        .error_for_status()?;
    }
    let (state, delivered) = command(&f, &cleanup_id).await?;
    assert_eq!(
        (state.as_str(), delivered),
        ("cancelled", 0),
        "never delivered"
    );
    assert_eq!(ran(&runtime, "cleanup")?, 0);
    assert_unsettled(&f, placement_id).await?;
    assert_named_in_fleet_health(&f, &host, placement_id).await?;
    Ok(())
}

/// Brief AC3, the retry path: a failed start retried while another placement
/// on the only machine is uncertain is not placed there. It waits, and says
/// why.
#[tokio::test]
async fn a_retried_start_is_not_placed_on_a_machine_with_an_uncertain_placement() -> Result<()> {
    let f = Fixture::new().await?;
    seed_pool(&f).await?;
    let runtime = Arc::new(FakeDocker::default());
    let machine = active_machine(&f, &f.origin, Arc::clone(&runtime)).await?;
    let host = machine.host.to_string();
    let uncertain = running_placement(&f, &machine).await?;

    // A second runner's start fails on the machine.
    runtime.fail_starts.store(true, Ordering::SeqCst);
    let workload = Uuid::new_v4();
    let failed = prepared_placement(&f, &machine, workload).await?;
    issue_start(&f, failed, workload, 30_000).await?;
    eventually("the failed start", || async {
        Ok((placement_state(&f, failed).await? == "failed").then_some(()))
    })
    .await?;
    // Meanwhile the first one's cleanup was cut short.
    sqlx::query("UPDATE workload_placements SET state='uncertain' WHERE id=?")
        .bind(uncertain.to_string())
        .execute(&f.database)
        .await?;
    assert!(authority(&f, &host).await?.is_some());

    let RetryOutcome::Retried(retry) = retry::retry_failed_start(&f.database, failed).await? else {
        bail!("the failed start was not retried");
    };
    FleetService::new(f.database.clone())
        .admit_queued(&Principal::Reconciler, 10)
        .await?;
    let placed: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM workload_placements WHERE workload_id=?")
            .bind(&retry.runner_id)
            .fetch_one(&f.database)
            .await?;
    assert_eq!(placed, 0, "the retry is not placed on the machine");
    let reason: Option<String> =
        sqlx::query_scalar("SELECT reason_code FROM workload_intents WHERE id=?")
            .bind(retry.operation_id.to_string())
            .fetch_one(&f.database)
            .await?;
    assert_eq!(reason.as_deref(), Some("uncertain_placements"));

    let _ = machine.stop.send(());
    assert_eq!(machine.running.await??, Stop::Shutdown);
    Ok(())
}

/// Approves and activates a recovered machine again, as an administrator
/// does once its agent has re-enrolled and reported its inventory.
async fn reapprove(f: &Fixture, host: &str, target: &str) -> Result<()> {
    let read = within("the recovered machine's inventory", || async {
        let read: Value = f
            .client
            .get(f.url(&format!("/hosts/{host}")))
            .header(header::COOKIE, &f.cookie)
            .send()
            .await?
            .json()
            .await?;
        Ok((read["item"]["approvalEvidence"]["state"] == "available").then_some(read))
    })
    .await?;
    let evidence = &read["item"]["approvalEvidence"];
    let approved = f
        .admin_post(&format!("/hosts/{host}/approve"))
        .json(&json!({
            "expectedRevision": evidence["expectedRevision"],
            "expectedInventoryRevision": evidence["expectedInventoryRevision"],
            "expectedInventoryDigest": evidence["expectedInventoryDigest"],
            "targetIds": [target],
        }))
        .send()
        .await?;
    assert_eq!(
        approved.status(),
        StatusCode::OK,
        "{}",
        approved.text().await?
    );
    let (backend, enabled): (String, bool) =
        sqlx::query_as("SELECT id,enabled FROM host_backends WHERE host_id=?")
            .bind(host)
            .fetch_one(&f.database)
            .await?;
    if !enabled {
        let response = f
            .admin_post(&format!("/hosts/{host}/backends/{backend}/enabled"))
            .json(&json!({"enabled": true}))
            .send()
            .await?;
        assert_eq!(response.status(), StatusCode::OK);
    }
    let revision: i64 = sqlx::query_scalar("SELECT revision FROM fleet_hosts WHERE id=?")
        .bind(host)
        .fetch_one(&f.database)
        .await?;
    let activated = f
        .admin_post(&format!("/hosts/{host}/lifecycle"))
        .json(&json!({"expectedRevision": revision, "lifecycle": "active"}))
        .send()
        .await?;
    assert_eq!(activated.status(), StatusCode::OK);
    Ok(())
}

/// Brief AC7 (design 6), the stale epoch: an administrator recovers a
/// machine while a placement on it is uncertain, which moves the machine to
/// a new epoch and leaves the placement on the old one. The machine still
/// works again: it gets work authority, takes no new work while the
/// placement is uncertain, and the placement's cleanup reaches the agent,
/// whose journal still owns the runner, and settles it on its proof.
#[tokio::test]
async fn an_uncertain_placement_from_before_a_recovery_is_settled_and_the_machine_works_again()
-> Result<()> {
    let f = Fixture::new().await?;
    seed_pool(&f).await?;
    let runtime = Arc::new(FakeDocker::default());
    let machine = active_machine(&f, &f.origin, Arc::clone(&runtime)).await?;
    let host = machine.host.to_string();
    let placement_id = running_placement(&f, &machine).await?;

    let _ = machine.stop.send(());
    assert_eq!(machine.running.await??, Stop::Shutdown);
    sqlx::query("UPDATE workload_placements SET state='uncertain' WHERE id=?")
        .bind(placement_id.to_string())
        .execute(&f.database)
        .await?;
    let revision: i64 = sqlx::query_scalar("SELECT revision FROM fleet_hosts WHERE id=?")
        .bind(&host)
        .fetch_one(&f.database)
        .await?;
    let recovery: Value = f
        .admin_post(&format!("/hosts/{host}/recover"))
        .header("idempotency-key", "recover-316")
        .json(&json!({"expectedRevision": revision}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let agent = supervisor(&f.origin, machine.journal.clone(), Arc::clone(&runtime))?;
    agent
        .enroll_replacing(recovery["code"].as_str().context("recovery code")?, None)
        .await?;
    let (stop, running) = run(agent);
    reapprove(&f, &host, &machine.target).await?;
    let epochs: (i64, i64) = sqlx::query_as(
        "SELECT h.epoch,p.host_epoch FROM fleet_hosts h JOIN workload_placements p ON p.host_id=h.id
          WHERE p.id=?",
    )
    .bind(placement_id.to_string())
    .fetch_one(&f.database)
    .await?;
    assert_eq!(
        epochs,
        (2, 1),
        "the placement is on the machine's old epoch"
    );

    authority_while_uncertain(&f, &host).await?;
    assert!(
        !targets::machine_ready(&f.database, "fleet-pool", &machine.profile_id).await?,
        "an uncertain placement of an old epoch still withholds new work"
    );
    issue(&f, placement_id, cleanup()?, "cleanup:old-epoch", 55_000).await?;
    eventually("the cleaned placement", || async {
        Ok((placement_state(&f, placement_id).await? == "cleaned").then_some(()))
    })
    .await?;
    assert_eq!(allocation_states(&f, placement_id).await?, ["released"]);
    assert!(targets::machine_ready(&f.database, "fleet-pool", &machine.profile_id).await?);

    let _ = stop.send(());
    assert_eq!(running.await??, Stop::Shutdown);
    Ok(())
}

// ---------------------------------------------------------------------------
// #331: an uncertain placement whose start was never confirmed. The server
// never learned its runtime object, so it asks the agent to clean whatever
// its journal binds to the placement: a cleanup by placement.
// ---------------------------------------------------------------------------

fn cleanup_by_placement() -> Result<AgentOperation> {
    Ok(serde_json::from_value(json!({"kind":"cleanup_placement"}))?)
}

/// The agent restarts part way through the placement's start, and its
/// recovery can't tell what the start left (Docker is not answering yet), so
/// the start's journaled answer is `unknown`: the placement is `uncertain`
/// with no confirmed start. Answers the restarted machine, its runtime (whose
/// lookup still can't tell) and the placement.
async fn unconfirmed_start(
    f: &Fixture,
    machine: Machine,
    runtime: &Arc<FakeDocker>,
) -> Result<(Machine, Arc<FakeDocker>, PlacementId)> {
    runtime.start_millis.store(60_000, Ordering::SeqCst);
    let workload = Uuid::new_v4();
    let placement_id = prepared_placement(f, &machine, workload).await?;
    issue_start(f, placement_id, workload, 30_000).await?;
    within("the start to begin", || async {
        Ok((ran(runtime, "start_runner")? == 1).then_some(()))
    })
    .await?;
    machine.running.abort();
    let restarted = Arc::new(FakeDocker::default());
    let (stop, running) = run(supervisor(
        &f.origin,
        machine.journal.clone(),
        Arc::clone(&restarted),
    )?);
    within("the start's unknown answer", || async {
        Ok((placement_state(f, placement_id).await? == "uncertain").then_some(()))
    })
    .await?;
    assert_eq!(
        restarted.lookups.load(Ordering::SeqCst),
        1,
        "the recovery looked for the runner once and could not tell"
    );
    assert!(
        gridops_core::fleet::placement::succeeded_evidence(
            &f.database,
            placement_id,
            "start_runner"
        )
        .await?
        .is_none(),
        "the start was never confirmed"
    );
    Ok((
        Machine {
            stop,
            running,
            ..machine
        },
        restarted,
        placement_id,
    ))
}

/// Brief AC1 and AC4 (#331): an uncertain placement whose start was never
/// confirmed, and whose container is still there. The cleanup by placement
/// is delivered to the agent, which looks the container up by its
/// environment again rather than trust the `unknown` its recovery journaled,
/// finds it and removes it. Its `Cleaned` answer settles the placement, and
/// the machine takes new work at once.
#[tokio::test]
async fn an_unconfirmed_start_is_cleaned_by_placement_and_the_machine_works_again() -> Result<()> {
    let f = Fixture::new().await?;
    seed_pool(&f).await?;
    let runtime = Arc::new(FakeDocker::default());
    let machine = active_machine(&f, &f.origin, Arc::clone(&runtime)).await?;
    let host = machine.host.to_string();
    let (machine, runtime, placement_id) = unconfirmed_start(&f, machine, &runtime).await?;
    authority_while_uncertain(&f, &host).await?;
    assert!(!targets::machine_ready(&f.database, "fleet-pool", &machine.profile_id).await?);

    // Docker answers now: the start's container is there.
    *runtime
        .runner_left
        .lock()
        .map_err(|_| anyhow::anyhow!("poisoned"))? = Some(StartRemains::Runner(container()?));
    let cleanup_id = issue(
        &f,
        placement_id,
        cleanup_by_placement()?,
        "cleanup:331",
        55_000,
    )
    .await?;
    eventually("the cleaned placement", || async {
        Ok((placement_state(&f, placement_id).await? == "cleaned").then_some(()))
    })
    .await?;
    let (state, delivered) = command(&f, &cleanup_id).await?;
    assert_eq!(state, "succeeded");
    assert!(delivered >= 1, "the cleanup was delivered: {delivered}");
    assert_eq!(
        runtime.lookups.load(Ordering::SeqCst),
        2,
        "the cleanup looked for the runner again"
    );
    assert_eq!(ran(&runtime, "cleanup")?, 1, "the container was removed");
    let absence: Option<i64> =
        sqlx::query_scalar("SELECT local_absence_proven_at FROM workload_placements WHERE id=?")
            .bind(placement_id.to_string())
            .fetch_one(&f.database)
            .await?;
    assert!(absence.is_some(), "the agent's proof is recorded");
    assert_eq!(allocation_states(&f, placement_id).await?, ["released"]);

    assert!(targets::machine_ready(&f.database, "fleet-pool", &machine.profile_id).await?);
    prepared_placement(&f, &machine, Uuid::new_v4()).await?;

    let _ = machine.stop.send(());
    assert_eq!(machine.running.await??, Stop::Shutdown);
    Ok(())
}

/// Brief AC5 (#331): the same, but the runtime still can't tell whether the
/// container is there. The agent claims nothing it can't prove: no
/// `Cleaned`, nothing is released, the placement stays uncertain, and fleet
/// health names it.
#[tokio::test]
async fn a_cleanup_by_placement_the_runtime_cannot_answer_settles_nothing() -> Result<()> {
    let f = Fixture::new().await?;
    seed_pool(&f).await?;
    let runtime = Arc::new(FakeDocker::default());
    let machine = active_machine(&f, &f.origin, Arc::clone(&runtime)).await?;
    let host = machine.host.to_string();
    let (machine, runtime, placement_id) = unconfirmed_start(&f, machine, &runtime).await?;
    authority_while_uncertain(&f, &host).await?;

    let cleanup_id = issue(
        &f,
        placement_id,
        cleanup_by_placement()?,
        "cleanup:331-unknown",
        55_000,
    )
    .await?;
    eventually("the cleanup's answer", || async {
        let (state, _) = command(&f, &cleanup_id).await?;
        Ok((!matches!(state.as_str(), "pending" | "delivered")).then_some(state))
    })
    .await?;
    assert_eq!(
        runtime.lookups.load(Ordering::SeqCst),
        2,
        "the cleanup looked for the runner again"
    );
    assert_eq!(ran(&runtime, "cleanup")?, 0, "nothing was removed");
    assert_unsettled(&f, placement_id).await?;
    assert_named_in_fleet_health(&f, &host, placement_id).await?;

    let _ = machine.stop.send(());
    assert_eq!(machine.running.await??, Stop::Shutdown);
    Ok(())
}
