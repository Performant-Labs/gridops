//! #397: an operator lifts a machine's start gate early, through the real API
//! binary. `POST /api/v1/fleet/hosts/{host_id}/start-gate/lift` takes no body
//! and answers `200 {"status": "lifted" | "not_gated", "item": <host read>}`.
//! A lift records one `fleet.host.start_gate_lifted` event and audit entry
//! naming who lifted it and when; a machine with no gate is left as it is.
//! The host read, the Overview alert and admission see the lift at once.
//!
//! Who may call it is also in `token_access::lift_route_negative_matrix`;
//! release pre-flight's view is in `release_preflight`; fleet health's
//! (cached) warning is in `crates/gridops-api/src/fleet/start_gate_lift_health_tests.rs`.

use std::sync::Arc;

use gridops_core::fleet::{
    FleetService, Principal, SubmitIntent, WorkloadKind,
    ids::{Generation, WorkloadId},
};

use super::{
    api_tokens::{member_cookie, member_fixture},
    placement::{FakeDocker, Machine, active_machine, seed_pool},
    start_retry::{overview_alerts, start_gate_alerts},
    *,
};

const MINUTE: i64 = 60_000;

/// The kind a lift is stored as, in `fleet_events.kind` and
/// `audit_events.action` (brief, "Implementation notes").
const LIFTED: &str = "fleet.host.start_gate_lifted";

fn lift_path(host: &str) -> String {
    format!("/hosts/{host}/start-gate/lift")
}

/// `failures` start failures on `host`, one a minute, the newest a minute ago.
async fn fail_starts(f: &Fixture, host: &str, failures: i64) -> Result<()> {
    let now = gridops_core::now_millis();
    for minutes in 1..=failures {
        sqlx::query(
            "INSERT INTO fleet_events (id,host_id,placement_id,target_id,kind,detail_json,created_at)
             VALUES (?,?,NULL,NULL,'placement_failed',?,?)",
        )
        .bind(Uuid::new_v4().to_string())
        .bind(host)
        .bind(json!({"reason": "start_deadline_expired", "message": "Timed out."}).to_string())
        .bind(now - minutes * MINUTE)
        .execute(&f.database)
        .await?;
    }
    Ok(())
}

/// An approved, active machine called `name` that reported a minute ago,
/// with `failures` start failures in the last few minutes. No agent runs.
async fn machine(f: &Fixture, name: &str, failures: i64) -> Result<String> {
    let issued = f.issue(name).await?;
    let response = f.consume(issued["code"].as_str().context("code")?).await?;
    assert_eq!(response.status(), StatusCode::CREATED);
    let body: Value = response.json().await?;
    let host = body["host_id"].as_str().context("host ID")?.to_owned();
    let seen = gridops_core::now_millis() - MINUTE;
    sqlx::query(
        "UPDATE fleet_hosts SET name=?,enrollment_state='approved',lifecycle_state='active',
           last_heartbeat_at=?,last_inventory_at=? WHERE id=?",
    )
    .bind(name)
    .bind(seen)
    .bind(seen)
    .bind(&host)
    .execute(&f.database)
    .await?;
    fail_starts(f, &host, failures).await?;
    Ok(host)
}

/// The machine's read, as the signed-in administrator sees it.
async fn read_host(f: &Fixture, host: &str) -> Result<Value> {
    let read: Value = f
        .client
        .get(f.url(&format!("/hosts/{host}")))
        .header(header::COOKIE, &f.cookie)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    Ok(read["item"].clone())
}

/// The policy revision and lifecycle, which a lift leaves alone.
async fn host_row(f: &Fixture, host: &str) -> Result<(i64, String)> {
    Ok(
        sqlx::query_as("SELECT revision,lifecycle_state FROM fleet_hosts WHERE id=?")
            .bind(host)
            .fetch_one(&f.database)
            .await?,
    )
}

/// Every audit entry and event, for "nothing was recorded".
async fn record_counts(f: &Fixture) -> Result<(i64, i64)> {
    Ok(sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM audit_events),(SELECT COUNT(*) FROM fleet_events)",
    )
    .fetch_one(&f.database)
    .await?)
}

async fn lift_events(f: &Fixture, host: &str) -> Result<Vec<(Option<String>, i64)>> {
    Ok(sqlx::query_as(
        "SELECT actor_user_id,created_at FROM fleet_events WHERE host_id=? AND kind=?",
    )
    .bind(host)
    .bind(LIFTED)
    .fetch_all(&f.database)
    .await?)
}

#[tokio::test]
async fn an_operator_lifts_a_gated_machine_and_the_host_read_and_overview_see_it_at_once()
-> Result<()> {
    let f = Fixture::new().await?;
    let host = machine(&f, "flaky-box", 3).await?;
    assert_eq!(read_host(&f, &host).await?["startGate"]["failures"], 3);
    assert_eq!(start_gate_alerts(&overview_alerts(&f).await?).len(), 1);
    let before = host_row(&f, &host).await?;

    let started = gridops_core::now_millis();
    let response = f.admin_post(&lift_path(&host)).send().await?;
    let finished = gridops_core::now_millis();
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = response.json().await?;
    assert_eq!(body["status"], "lifted", "{body}");
    // The machine's new read: the gate is gone.
    assert_eq!(body["item"]["id"], host.as_str(), "{body}");
    assert_eq!(body["item"]["projection"], "host", "{body}");
    assert_eq!(body["item"]["startGate"], Value::Null, "{body}");

    // One event, saying who lifted it and when.
    let events = lift_events(&f, &host).await?;
    assert_eq!(events.len(), 1, "{events:?}");
    let (actor, at) = &events[0];
    assert_eq!(actor.as_deref(), Some("fleet-user"));
    assert!(
        (started..=finished).contains(at),
        "lifted at {at}, outside {started}..={finished}"
    );
    // And one audit entry, like the other machine actions.
    let audit: Vec<(Option<String>, String, String, i64)> = sqlx::query_as(
        "SELECT actor_user_id,target_type,target_id,created_at FROM audit_events WHERE action=?",
    )
    .bind(LIFTED)
    .fetch_all(&f.database)
    .await?;
    assert_eq!(
        audit,
        [(
            Some("fleet-user".to_owned()),
            "host".to_owned(),
            host.clone(),
            *at
        )]
    );

    // Every reader sees it at once: the host read and the Overview alert.
    assert_eq!(read_host(&f, &host).await?["startGate"], Value::Null);
    assert!(start_gate_alerts(&overview_alerts(&f).await?).is_empty());
    // Nothing else about the machine changed: no revision bump, same lifecycle.
    assert_eq!(host_row(&f, &host).await?, before);

    // The machine's events list shows the lift.
    let page: Value = f
        .client
        .get(f.url(&format!("/hosts/{host}/events?limit=100")))
        .header(header::COOKIE, &f.cookie)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let kinds: Vec<&str> = page["items"]
        .as_array()
        .context("event items")?
        .iter()
        .filter_map(|event| event["kind"].as_str())
        .collect();
    assert_eq!(
        kinds
            .iter()
            .filter(|kind| **kind == "start_gate_lifted")
            .count(),
        1,
        "{kinds:?}"
    );
    Ok(())
}

#[tokio::test]
async fn lifting_a_machine_with_no_gate_changes_nothing_and_says_so() -> Result<()> {
    let f = Fixture::new().await?;
    // Two failures: not enough to set it aside.
    let host = machine(&f, "steady-box", 2).await?;
    assert_eq!(read_host(&f, &host).await?["startGate"], Value::Null);
    let before = (host_row(&f, &host).await?, record_counts(&f).await?);

    let response = f.admin_post(&lift_path(&host)).send().await?;
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = response.json().await?;
    assert_eq!(body["status"], "not_gated", "{body}");
    assert_eq!(body["item"]["id"], host.as_str(), "{body}");
    assert_eq!(body["item"]["startGate"], Value::Null, "{body}");
    // No event, no audit entry, no revision bump.
    assert_eq!(
        (host_row(&f, &host).await?, record_counts(&f).await?),
        before
    );
    Ok(())
}

/// Brief: "a user with read access only gets 403". A read grant on the
/// machine shows them its full read (and so the button), but only a system
/// administrator, or a token with `fleet:operate`, may lift the gate.
#[tokio::test]
async fn a_user_with_read_access_only_is_refused_and_the_gate_stays() -> Result<()> {
    let f = member_fixture().await?;
    let host = machine(&f, "flaky-box", 3).await?;
    sqlx::query("INSERT INTO host_user_grants (host_id,user_id,permission) VALUES (?,'fleet-member','read')")
        .bind(&host)
        .execute(&f.database)
        .await?;
    let reader = member_cookie(&f).await?;
    let before = record_counts(&f).await?;

    let refused = f
        .client
        .post(f.url(&lift_path(&host)))
        .header(header::COOKIE, &reader)
        .header(header::ORIGIN, &f.origin)
        .send()
        .await?;
    error(refused, StatusCode::FORBIDDEN, "forbidden").await?;
    assert_eq!(
        record_counts(&f).await?,
        before,
        "the refusal recorded something"
    );
    assert_eq!(read_host(&f, &host).await?["startGate"]["failures"], 3);

    // A machine that doesn't exist is not found, for an administrator too.
    error(
        f.admin_post(&lift_path("00000000-0000-4000-8000-0000000000aa"))
            .send()
            .await?,
        StatusCode::NOT_FOUND,
        "not_found",
    )
    .await?;
    Ok(())
}

/// Queues one more runner of the pool, which only `machine` could take, and
/// runs admission once; returns why the runner still waits, if it does.
async fn queue_runner(f: &Fixture, machine: &Machine, workload: Uuid) -> Result<Option<String>> {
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
    sqlx::query("UPDATE fleet_hosts SET max_pending_prepares=64 WHERE id=?")
        .bind(machine.host.to_string())
        .execute(&f.database)
        .await?;
    let service = FleetService::new(f.database.clone());
    service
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
    service.admit_queued(&Principal::Reconciler, 10).await?;
    Ok(sqlx::query_scalar(
        "SELECT reason_code FROM workload_intents WHERE workload_id=? AND status='queued'",
    )
    .bind(workload.to_string())
    .fetch_optional(&f.database)
    .await?
    .flatten())
}

/// Admission uses the same gate: the runner waiting on the only machine is
/// placed there as soon as the gate is lifted, with nothing else changed.
#[tokio::test]
async fn admission_places_the_waiting_runner_on_a_lifted_machine_at_once() -> Result<()> {
    let f = Fixture::new().await?;
    seed_pool(&f).await?;
    let machine = active_machine(&f, &f.origin, Arc::new(FakeDocker::default())).await?;
    let host = machine.host.to_string();
    fail_starts(&f, &host, 3).await?;

    let runner = Uuid::new_v4();
    assert_eq!(
        queue_runner(&f, &machine, runner).await?.as_deref(),
        Some("machines_failing_starts")
    );

    let response = f.admin_post(&lift_path(&host)).send().await?;
    assert_eq!(response.status(), StatusCode::OK);
    FleetService::new(f.database.clone())
        .admit_queued(&Principal::Reconciler, 10)
        .await?;
    let placed: Option<String> =
        sqlx::query_scalar("SELECT host_id FROM workload_placements WHERE workload_id=?")
            .bind(runner.to_string())
            .fetch_optional(&f.database)
            .await?;
    assert_eq!(placed.as_deref(), Some(host.as_str()));
    Ok(())
}
