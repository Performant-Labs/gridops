//! A host recovers by itself when a command's deadline passes without its
//! answer. The real agent talks to the API binary through a proxy that loses
//! replies the way a failing API or network does; nothing repairs the
//! database by hand.

use std::{
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, AtomicI64, Ordering},
    },
    time::Instant,
};

use axum::{
    body::{Body, Bytes},
    extract::State,
    http::Request,
    response::IntoResponse,
};
use gridops_core::fleet::{
    ids::{PlacementId, ResultId},
    placement,
    protocol::{
        agent::{AgentOperation, CommandScope, LocalResourceIdentity},
        outcomes::{AgentCommandResult, CommandOutcome, UncertainCode},
        primitives::{Sha256Digest, WireTimestamp},
    },
};
use gridops_host_agent::supervisor::Stop;
use secrecy::ExposeSecret as _;

use super::{
    placement::{
        FakeDocker, active_machine, active_machine_on, admitted_placement, issue, issue_start,
        placement_state, prepared_placement, run, seed_pool, supervisor,
    },
    *,
};

/// Replies the proxy loses.
#[derive(Default)]
pub(super) struct Faults {
    /// Result posts fail before they reach the API.
    pub(super) refuse_results: AtomicBool,
    /// The next poll reply carrying a command reaches the API, which records
    /// the command as delivered, but never the agent.
    swallow_command: AtomicBool,
    /// Requests for registration material wait while this is set.
    pub(super) hold_bootstrap: AtomicBool,
    /// Requests whose path ends with the suffix are answered with the status
    /// without reaching the API, as many times as the count says
    /// (`usize::MAX`: until healed).
    injected: Mutex<Vec<(&'static str, StatusCode, usize)>>,
    /// When positive, heartbeat and inventory replies grant an observation
    /// lease this many milliseconds long, so a test needn't wait out the
    /// API's 90 s.
    short_lease_millis: AtomicI64,
    /// Every request the proxy answered.
    seen: Mutex<Vec<Seen>>,
}

/// A request as the proxy saw it, and how it was answered.
#[derive(Clone)]
pub(super) struct Seen {
    pub(super) path: String,
    pub(super) body: Bytes,
    /// When it arrived.
    pub(super) at: Instant,
    /// The same moment, as the wall-clock milliseconds leases are given in.
    pub(super) at_millis: i64,
    /// When it was answered.
    pub(super) answered: Instant,
    pub(super) status: StatusCode,
    /// The lease the reply granted, when the proxy shortened it.
    pub(super) lease_expires_at: Option<i64>,
}

impl Faults {
    /// Answers the next `times` requests whose path ends with `suffix` with
    /// `status`.
    pub(super) fn fail(&self, suffix: &'static str, status: StatusCode, times: usize) {
        self.injected
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((suffix, status, times));
    }

    /// Lets requests whose path ends with `suffix` through again.
    pub(super) fn heal(&self, suffix: &str) {
        self.injected
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|(injected, _, _)| *injected != suffix);
    }

    pub(super) fn shorten_leases(&self, millis: i64) {
        self.short_lease_millis.store(millis, Ordering::SeqCst);
    }

    /// The requests whose path ends with `suffix`, in the order they arrived.
    pub(super) fn seen(&self, suffix: &str) -> Vec<Seen> {
        let mut seen: Vec<Seen> = self
            .seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .filter(|seen| seen.path.ends_with(suffix))
            .cloned()
            .collect();
        seen.sort_by_key(|seen| seen.at);
        seen
    }

    fn injected(&self, path: &str) -> Option<StatusCode> {
        let mut injected = self.injected.lock().unwrap_or_else(PoisonError::into_inner);
        let (_, status, times) = injected
            .iter_mut()
            .find(|(suffix, _, times)| path.ends_with(suffix) && *times > 0)?;
        if *times != usize::MAX {
            *times -= 1;
        }
        Some(*status)
    }
}

pub(super) struct Proxy {
    pub(super) origin: String,
    pub(super) faults: Arc<Faults>,
}

impl Proxy {
    pub(super) async fn start(upstream: &str) -> Result<Self> {
        let faults = Arc::new(Faults::default());
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
        let origin = format!("http://{}", listener.local_addr()?);
        let state = (Arc::clone(&faults), upstream.to_owned(), Client::new());
        let app = axum::Router::new()
            .fallback(forward)
            .with_state(Arc::new(state));
        tokio::spawn(async move { axum::serve(listener, app).await });
        Ok(Self { origin, faults })
    }
}

async fn forward(
    State(state): State<Arc<(Arc<Faults>, String, Client)>>,
    request: Request<Body>,
) -> axum::response::Response {
    let (faults, upstream, client) = state.as_ref();
    let (at, at_millis) = (Instant::now(), gridops_core::now_millis());
    let path = request
        .uri()
        .path_and_query()
        .map_or("/", |path| path.as_str())
        .to_owned();
    let method = request.method().clone();
    let headers = request.headers().clone();
    let Ok(body) = axum::body::to_bytes(request.into_body(), 4 * 1024 * 1024).await else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let answer = |status: StatusCode, lease_expires_at: Option<i64>| {
        faults
            .seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(Seen {
                path: path.clone(),
                body: body.clone(),
                at,
                at_millis,
                answered: Instant::now(),
                status,
                lease_expires_at,
            });
    };
    let unavailable = || {
        answer(StatusCode::SERVICE_UNAVAILABLE, None);
        StatusCode::SERVICE_UNAVAILABLE.into_response()
    };
    if let Some(status) = faults.injected(&path) {
        answer(status, None);
        return status.into_response();
    }
    if path.ends_with("/commands/result") && faults.refuse_results.load(Ordering::SeqCst) {
        return unavailable();
    }
    while path.ends_with("/bootstrap") && faults.hold_bootstrap.load(Ordering::SeqCst) {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let mut forwarded = client.request(method, format!("{upstream}{path}"));
    for (name, value) in &headers {
        if name != header::HOST {
            forwarded = forwarded.header(name, value);
        }
    }
    let Ok(response) = forwarded.body(body.clone()).send().await else {
        return unavailable();
    };
    let status = response.status();
    let headers = response.headers().clone();
    let Ok(mut bytes) = response.bytes().await else {
        return unavailable();
    };
    if path.ends_with("/commands/poll")
        && serde_json::from_slice::<Value>(&bytes)
            .is_ok_and(|body| body["commands"].as_array().is_some_and(|c| !c.is_empty()))
        && faults.swallow_command.swap(false, Ordering::SeqCst)
    {
        return unavailable();
    }
    let short = faults.short_lease_millis.load(Ordering::SeqCst);
    let mut lease_expires_at = None;
    if short > 0
        && status.is_success()
        && (path.ends_with("/heartbeat") || path.ends_with("/inventory"))
    {
        let expires = gridops_core::now_millis() + short;
        if let Some(shortened) = shorten_lease(&bytes, expires) {
            bytes = shortened;
            lease_expires_at = Some(expires);
        }
    }
    answer(status, lease_expires_at);
    let mut reply = (status, bytes).into_response();
    for name in [header::CONTENT_TYPE, header::CACHE_CONTROL] {
        if let Some(value) = headers.get(&name) {
            reply.headers_mut().insert(name, value.clone());
        }
    }
    reply
}

/// A heartbeat or inventory reply whose observation lease ends at
/// `expires`.
fn shorten_lease(reply: &[u8], expires: i64) -> Option<Bytes> {
    let mut reply: Value = serde_json::from_slice(reply).ok()?;
    reply.get_mut("lease")?["expires_at"] =
        serde_json::to_value(WireTimestamp::from_millis(expires).ok()?).ok()?;
    Some(serde_json::to_vec(&reply).ok()?.into())
}

/// The agent backs off for up to half a minute between reconnects.
pub(super) async fn within<T, F, Fut>(what: &str, mut probe: F) -> Result<T>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<Option<T>>>,
{
    // A deadline, not a count of tries, so each probe's own time counts too (#337).
    let deadline = tokio::time::Instant::now() + Duration::from_secs(45);
    loop {
        if let Some(value) = probe().await? {
            return Ok(value);
        }
        if tokio::time::Instant::now() >= deadline {
            bail!("timed out waiting for {what} (45 s)");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn has_authority(f: &Fixture, host: &str) -> Result<Option<()>> {
    let expires: Option<i64> =
        sqlx::query_scalar("SELECT authority_expires_at FROM fleet_hosts WHERE id=?")
            .bind(host)
            .fetch_one(&f.database)
            .await?;
    Ok(expires
        .is_some_and(|expires| expires > gridops_core::now_millis())
        .then_some(()))
}

pub(super) async fn agent_session(f: &Fixture, host: &str) -> Result<Option<String>> {
    Ok(
        sqlx::query_scalar("SELECT agent_session_id FROM fleet_hosts WHERE id=?")
            .bind(host)
            .fetch_one(&f.database)
            .await?,
    )
}

/// The placement's start command: its state and how often it was delivered.
async fn start_command(f: &Fixture, placement: PlacementId) -> Result<(String, i64)> {
    Ok(sqlx::query_as(
        "SELECT state,attempt_count FROM host_commands WHERE placement_id=? AND kind='start_runner'",
    )
    .bind(placement.to_string())
    .fetch_one(&f.database)
    .await?)
}

fn starts(runtime: &FakeDocker) -> Result<usize> {
    Ok(runtime
        .operations
        .lock()
        .map_err(|_| anyhow::anyhow!("poisoned"))?
        .iter()
        .filter(|operation| **operation == "start_runner")
        .count())
}

/// The `placement_failed` events recorded for the placement, oldest first,
/// as their detail objects.
async fn failure_events(f: &Fixture, placement: PlacementId) -> Result<Vec<Value>> {
    let rows: Vec<String> = sqlx::query_scalar(
        "SELECT detail_json FROM fleet_events WHERE placement_id=? AND kind='placement_failed'
          ORDER BY cursor",
    )
    .bind(placement.to_string())
    .fetch_all(&f.database)
    .await?;
    rows.iter()
        .map(|row| Ok(serde_json::from_str(row)?))
        .collect()
}

/// The one recorded failure of the placement, checked to carry the reason
/// and a message, and mirrored on its runner row.
async fn the_failure(f: &Fixture, placement: PlacementId, reason: &str) -> Result<Value> {
    let mut events = failure_events(f, placement).await?;
    assert_eq!(events.len(), 1, "one placement_failed event: {events:?}");
    let detail = events.remove(0);
    assert_eq!(detail["reason"], reason, "{detail}");
    let message = detail["message"].as_str().context("message")?;
    assert!(!message.is_empty());
    let runner: Option<String> = sqlx::query_scalar(
        "SELECT r.failure_reason FROM runners r JOIN workload_placements p ON p.workload_id=r.id
          WHERE p.id=?",
    )
    .bind(placement.to_string())
    .fetch_one(&f.database)
    .await?;
    assert_eq!(runner.as_deref(), Some(message));
    Ok(detail)
}

async fn allocation_states(f: &Fixture, placement: PlacementId) -> Result<Vec<String>> {
    Ok(sqlx::query_scalar(
        "SELECT DISTINCT state FROM capacity_allocations WHERE placement_id=? ORDER BY state",
    )
    .bind(placement.to_string())
    .fetch_all(&f.database)
    .await?)
}

/// The 2026-10-14 lockout: the agent ran a start, but the API failed its
/// result post, and the deadline passed before the agent got through again.
/// The placement went uncertain and the host lost work authority for good.
#[tokio::test]
async fn host_recovers_when_a_started_runner_result_is_lost_past_its_deadline() -> Result<()> {
    let f = Fixture::new().await?;
    seed_pool(&f).await?;
    let proxy = Proxy::start(&f.origin).await?;
    let runtime = Arc::new(FakeDocker::default());
    let machine = active_machine(&f, &proxy.origin, Arc::clone(&runtime)).await?;
    let host = machine.host.to_string();
    let workload = Uuid::new_v4();
    let placement_id = prepared_placement(&f, &machine, workload).await?;

    proxy.faults.refuse_results.store(true, Ordering::SeqCst);
    issue_start(&f, placement_id, workload, 7_000).await?;
    within("the start to run", || async {
        Ok(runtime
            .operations
            .lock()
            .map_err(|_| anyhow::anyhow!("poisoned"))?
            .contains(&"start_runner")
            .then_some(()))
    })
    .await?;
    tokio::time::sleep(Duration::from_secs(7)).await;
    // Any poll for the host now finds the start past its deadline without
    // an answer: the placement is uncertain, which withholds new work.
    let identity = machine.journal.identity().await?.context("identity")?;
    let poll = inventory::agent_post(
        &f,
        &host,
        identity.credential.expose_secret(),
        "commands/poll",
    )
    .json(&json!({"authority_session_id":Uuid::new_v4(),"wait_ms":0,"limit":1}))
    .send()
    .await?;
    assert_eq!(poll.status(), StatusCode::OK);
    assert_eq!(placement_state(&f, placement_id).await?, "uncertain");

    // Once its posts get through, the agent delivers the journaled result
    // before anything else, the start counts as done, and the host works.
    proxy.faults.refuse_results.store(false, Ordering::SeqCst);
    within("the placement to run", || async {
        Ok((placement_state(&f, placement_id).await? == "running").then_some(()))
    })
    .await?;
    assert_eq!(allocation_states(&f, placement_id).await?, ["committed"]);
    within("work authority", || has_authority(&f, &host)).await?;

    let _ = machine.stop.send(());
    assert_eq!(machine.running.await??, Stop::Shutdown);
    Ok(())
}

/// The 2026-10-21 lockout: the Mac rebooted while preparing a runner. Back
/// up, its agent found the prepare in its journal without a result and
/// reported its effect as unknown, so the placement went uncertain and the
/// Mac took no work until an administrator repaired it. A prepare starts
/// nothing, so the machine now keeps working: the agent reports a prepare
/// that journaled no environment as not done, and the API fails one that an
/// older agent still reports as unknown.
async fn restart_mid_prepare(older_agent: bool) -> Result<()> {
    let f = Fixture::new().await?;
    seed_pool(&f).await?;
    let runtime = Arc::new(FakeDocker::default());
    runtime.hold_prepare.store(true, Ordering::SeqCst);
    let machine = active_machine(&f, &f.origin, Arc::clone(&runtime)).await?;
    let host = machine.host.to_string();
    let placement_id = admitted_placement(&f, &machine, Uuid::new_v4()).await?;
    within("the prepare to start", || async {
        Ok(runtime
            .operations
            .lock()
            .map_err(|_| anyhow::anyhow!("poisoned"))?
            .contains(&"prepare_environment")
            .then_some(()))
    })
    .await?;

    // The machine goes down part way through the prepare.
    let session = agent_session(&f, &host).await?;
    machine.running.abort();
    if older_agent {
        let (envelope, _) = machine
            .journal
            .undelivered(0)
            .await?
            .pop()
            .context("journaled prepare")?;
        machine
            .journal
            .complete(&AgentCommandResult {
                result_id: ResultId::try_new(Uuid::new_v4())?,
                command_id: envelope.command_id,
                operation_id: envelope.operation_id,
                host_id: envelope.host_id,
                host_epoch: envelope.host_epoch,
                control_plane_incarnation: envelope.control_plane_incarnation,
                authority_session_id: envelope.authority_session_id,
                generation: match envelope.scope {
                    CommandScope::Placement { generation, .. } => Some(generation),
                    CommandScope::Host => None,
                },
                scope: envelope.scope.clone(),
                request_hash: Sha256Digest::try_from(envelope.request_hash.clone())?,
                observed_at: WireTimestamp::from_millis(gridops_core::now_millis())?,
                outcome: CommandOutcome::Uncertain {
                    code: UncertainCode::LocalStateUnknown,
                    diagnostic: None,
                },
            })
            .await?;
    }
    let restarted = Arc::new(FakeDocker::default());
    let (stop, running) = run(supervisor(
        &f.origin,
        machine.journal.clone(),
        Arc::clone(&restarted),
    )?);

    within("the prepare to settle", || async {
        Ok((placement_state(&f, placement_id).await? == "failed").then_some(()))
    })
    .await?;
    assert_eq!(allocation_states(&f, placement_id).await?, ["released"]);
    let reported: String = sqlx::query_scalar(
        "SELECT json_extract(r.result_json,'$.outcome.kind') FROM host_command_results r
           JOIN host_commands c ON c.id=r.command_id
          WHERE c.placement_id=? AND c.kind='prepare_environment'",
    )
    .bind(placement_id.to_string())
    .fetch_one(&f.database)
    .await?;
    assert_eq!(reported, if older_agent { "uncertain" } else { "failed" });
    let failure = the_failure(
        &f,
        placement_id,
        if older_agent {
            "agent_outcome_unknown"
        } else {
            "agent_reported"
        },
    )
    .await?;
    assert_eq!(failure["command_kind"], "prepare_environment");
    assert!(failure["agent_code"].is_string(), "{failure}");
    within("a new session", || async {
        Ok((agent_session(&f, &host).await? != session).then_some(()))
    })
    .await?;
    within("work authority", || has_authority(&f, &host)).await?;
    assert!(
        restarted
            .operations
            .lock()
            .map_err(|_| anyhow::anyhow!("poisoned"))?
            .is_empty()
    );

    let _ = stop.send(());
    assert_eq!(running.await??, Stop::Shutdown);
    Ok(())
}

#[tokio::test]
async fn a_machine_that_restarts_mid_prepare_keeps_working() -> Result<()> {
    restart_mid_prepare(false).await
}

#[tokio::test]
async fn an_older_agent_that_restarts_mid_prepare_keeps_working() -> Result<()> {
    restart_mid_prepare(true).await
}

/// The 2026-10-14 21:05 lockout: the API recorded a command as delivered,
/// but its poll reply never reached the agent. It could never answer, so the
/// command went uncertain at its deadline.
#[tokio::test]
async fn host_recovers_when_a_delivered_command_never_reaches_it() -> Result<()> {
    let f = Fixture::new().await?;
    seed_pool(&f).await?;
    let proxy = Proxy::start(&f.origin).await?;
    let runtime = Arc::new(FakeDocker::default());
    let machine = active_machine(&f, &proxy.origin, Arc::clone(&runtime)).await?;
    let host = machine.host.to_string();
    let workload = Uuid::new_v4();
    let placement_id = prepared_placement(&f, &machine, workload).await?;

    proxy.faults.swallow_command.store(true, Ordering::SeqCst);
    issue_start(&f, placement_id, workload, 30_000).await?;
    // The lost reply ends the agent's session. Reconnecting, it reports
    // that it holds no other results, so the start never ran: its capacity
    // is released and the runner fails, long before the deadline.
    within("the unreceived start to settle", || async {
        Ok((placement_state(&f, placement_id).await? == "failed").then_some(()))
    })
    .await?;
    assert!(!proxy.faults.swallow_command.load(Ordering::SeqCst));
    let command: String = sqlx::query_scalar(
        "SELECT state FROM host_commands WHERE placement_id=? AND kind='start_runner'",
    )
    .bind(placement_id.to_string())
    .fetch_one(&f.database)
    .await?;
    assert_eq!(command, "cancelled");
    let failure = the_failure(&f, placement_id, "agent_session_lost").await?;
    assert_eq!(failure["command_kind"], "start_runner");
    assert_eq!(failure["session"], "reconnected");
    assert_eq!(allocation_states(&f, placement_id).await?, ["released"]);
    assert!(
        !runtime
            .operations
            .lock()
            .map_err(|_| anyhow::anyhow!("poisoned"))?
            .contains(&"start_runner")
    );
    within("work authority", || has_authority(&f, &host)).await?;

    let _ = machine.stop.send(());
    assert_eq!(machine.running.await??, Stop::Shutdown);
    Ok(())
}

/// The 2026-10-16 12:07 lockout: three starts went to the Mac together. Its
/// agent ran them one by one, each took 30 s under load, and it refused the
/// third as expired. With no answer, that start went uncertain and the Mac
/// took no work until its agent restarted. Commands now leave one at a time,
/// so a start that waits too long expires in the API's outbox instead: it's
/// cancelled, its capacity released, and the machine keeps working. This
/// holds for agents that predate the fix. Commands leave earliest deadline
/// first (#318), so the start that runs first is the one with the earlier
/// deadline, and the one behind it has the later.
#[tokio::test]
async fn a_start_queued_behind_a_slow_one_expires_before_reaching_the_machine() -> Result<()> {
    let f = Fixture::new().await?;
    seed_pool(&f).await?;
    let runtime = Arc::new(FakeDocker::default());
    let machine = active_machine(&f, &f.origin, Arc::clone(&runtime)).await?;
    let host = machine.host.to_string();
    // The machine runs both runners at once. Its default budget follows the
    // test host's CPU count, which on a 2-CPU runner fits only one, so an
    // administrator sets a budget for two.
    sqlx::query(
        "UPDATE host_resource_domains SET cpu_millis=4000,revision=revision+1
          WHERE host_id=? AND parent_domain_id IS NULL",
    )
    .bind(&host)
    .execute(&f.database)
    .await?;
    let (first, second) = (Uuid::new_v4(), Uuid::new_v4());
    let slow = prepared_placement(&f, &machine, first).await?;
    let queued = prepared_placement(&f, &machine, second).await?;
    let session = agent_session(&f, &host).await?;

    runtime.start_millis.store(6_500, Ordering::SeqCst);
    issue_start(&f, slow, first, 9_000).await?;
    issue_start(&f, queued, second, 9_500).await?;
    within("the slow start", || async {
        Ok((placement_state(&f, slow).await? == "running").then_some(()))
    })
    .await?;
    within("the queued start to settle", || async {
        Ok((placement_state(&f, queued).await? == "failed").then_some(()))
    })
    .await?;
    assert_eq!(
        start_command(&f, queued).await?,
        ("cancelled".to_owned(), 0)
    );
    assert_eq!(starts(&runtime)?, 1);
    let failure = the_failure(&f, queued, "start_deadline_expired").await?;
    assert_eq!(failure["command_kind"], "start_runner");
    assert_eq!(failure["allowed_ms"], 9_500);
    assert_eq!(failure["delivered"], false);
    assert!(failure["elapsed_ms"].as_i64().is_some_and(|ms| ms > 0));
    assert!(failure_events(&f, slow).await?.is_empty());
    // The machine's own read says what failed.
    let read = |path: String| f.client.get(f.url(&path)).header(header::COOKIE, &f.cookie);
    let detail: Value = read(format!("/hosts/{host}"))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(detail["item"]["failedPlacementsLastHour"], 1);
    let recent = &detail["item"]["recentPlacementFailures"];
    assert_eq!(recent.as_array().map(Vec::len), Some(1), "{recent}");
    assert_eq!(recent[0]["reason"], "start_deadline_expired");
    assert_eq!(recent[0]["count"], 1);
    assert_eq!(recent[0]["latestPlacementId"], queued.to_string());
    assert_eq!(recent[0]["message"], failure["message"]);
    assert!(recent[0]["latestAt"].is_string());
    let events: Value = read(format!("/hosts/{host}/events?limit=100"))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let kinds: Vec<&str> = events["items"]
        .as_array()
        .context("events")?
        .iter()
        .filter_map(|event| event["kind"].as_str())
        .collect();
    assert!(kinds.contains(&"placement_failed"), "{kinds:?}");
    assert_eq!(allocation_states(&f, queued).await?, ["released"]);
    assert_eq!(allocation_states(&f, slow).await?, ["committed"]);
    within("work authority", || has_authority(&f, &host)).await?;
    assert_eq!(agent_session(&f, &host).await?, session);

    let _ = machine.stop.send(());
    assert_eq!(machine.running.await??, Stop::Shutdown);
    Ok(())
}

/// A start can still reach the machine too late to run: here its
/// registration material arrives after the deadline, by which time the API
/// holds the start uncertain and the machine has no work. The agent answers
/// that it never ran the start, and that settles it: the runner fails, its
/// capacity is released, and the machine works again with no restart.
#[tokio::test]
async fn host_recovers_when_its_agent_gets_a_start_too_late_to_run() -> Result<()> {
    let f = Fixture::new().await?;
    seed_pool(&f).await?;
    let proxy = Proxy::start(&f.origin).await?;
    let runtime = Arc::new(FakeDocker::default());
    let machine = active_machine(&f, &proxy.origin, Arc::clone(&runtime)).await?;
    let host = machine.host.to_string();
    let workload = Uuid::new_v4();
    let placement_id = prepared_placement(&f, &machine, workload).await?;
    let session = agent_session(&f, &host).await?;

    proxy.faults.hold_bootstrap.store(true, Ordering::SeqCst);
    issue_start(&f, placement_id, workload, 7_000).await?;
    within("the start to reach the agent", || async {
        Ok((start_command(&f, placement_id).await?.0 == "delivered").then_some(()))
    })
    .await?;
    tokio::time::sleep(Duration::from_secs(7)).await;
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
    assert_eq!(placement_state(&f, placement_id).await?, "uncertain");

    proxy.faults.hold_bootstrap.store(false, Ordering::SeqCst);
    within("the late start to settle", || async {
        Ok((placement_state(&f, placement_id).await? == "failed").then_some(()))
    })
    .await?;
    assert_eq!(start_command(&f, placement_id).await?.0, "failed");
    let failure = the_failure(&f, placement_id, "agent_reported").await?;
    assert_eq!(failure["command_kind"], "start_runner");
    assert_eq!(failure["agent_code"], "deadline");
    assert_eq!(allocation_states(&f, placement_id).await?, ["released"]);
    assert_eq!(starts(&runtime)?, 0);
    within("work authority", || has_authority(&f, &host)).await?;
    assert_eq!(agent_session(&f, &host).await?, session);

    let _ = machine.stop.send(());
    assert_eq!(machine.running.await??, Stop::Shutdown);
    Ok(())
}

/// The 2026-10-16 deploy: the API restarted while a machine's runner was
/// mid-job, with an inspect delivered but its answer not yet in. The agent's
/// long poll drops, it reconnects to the new process with a new session and
/// hands over the journaled answer. Nothing reads the restart as the runner
/// exiting: the placement keeps running, its capacity stays committed, and
/// the runtime is never told to stop or clean it up.
#[tokio::test]
async fn an_api_restart_leaves_a_running_runner_alone() -> Result<()> {
    let mut f = Fixture::new().await?;
    seed_pool(&f).await?;
    let proxy = Proxy::start(&f.origin).await?;
    let runtime = Arc::new(FakeDocker::default());
    runtime.alive.store(true, Ordering::SeqCst);
    let machine = active_machine(&f, &proxy.origin, Arc::clone(&runtime)).await?;
    let host = machine.host.to_string();
    let workload = Uuid::new_v4();
    let placement_id = prepared_placement(&f, &machine, workload).await?;
    issue_start(&f, placement_id, workload, 30_000).await?;
    within("the runner to start", || async {
        Ok((placement_state(&f, placement_id).await? == "running").then_some(()))
    })
    .await?;
    let database = f.database.clone();
    let session = || async {
        Ok::<_, anyhow::Error>(
            sqlx::query_scalar::<_, Option<String>>(
                "SELECT agent_session_id FROM fleet_hosts WHERE id=?",
            )
            .bind(&host)
            .fetch_one(&database)
            .await?,
        )
    };
    let before = session().await?.context("agent session")?;

    proxy.faults.refuse_results.store(true, Ordering::SeqCst);
    let inspect = issue(
        &f,
        placement_id,
        AgentOperation::Inspect {
            expected_resource: LocalResourceIdentity::Docker {
                object_id: gridops_core::fleet::ids::UpstreamText::new("fake-container")?,
            },
        },
        "inspect:before-restart",
        25_000,
    )
    .await?;
    let inspected = || async {
        Ok::<_, anyhow::Error>(
            sqlx::query_scalar::<_, String>(
                "SELECT state FROM host_commands WHERE placement_id=? AND kind='inspect'",
            )
            .bind(placement_id.to_string())
            .fetch_one(&database)
            .await?,
        )
    };
    // The API marks the inspect delivered before its poll reply reaches the
    // agent, so a restart then can lose the reply: the agent never runs the
    // inspect and the reconnect cancels it. Restart only once the agent ran
    // it and journaled the answer, which its refused result post shows.
    within("the inspect to reach the agent", || async {
        Ok((inspected().await? == "delivered").then_some(()))
    })
    .await?;
    within(
        "the agent to run the inspect and post its answer",
        || async {
            let ran = runtime
                .operations
                .lock()
                .map_err(|_| anyhow::anyhow!("poisoned"))?
                .contains(&"inspect");
            let refused = proxy.faults.seen("/commands/result").iter().any(|seen| {
                seen.status == StatusCode::SERVICE_UNAVAILABLE
                    && String::from_utf8_lossy(&seen.body).contains(&inspect)
            });
            Ok((ran && refused).then_some(()))
        },
    )
    .await?;

    f.restart(Duration::from_secs(2)).await?;
    proxy.faults.refuse_results.store(false, Ordering::SeqCst);
    within("the agent to reconnect", || async {
        let current = session().await?;
        Ok((current.is_some_and(|current| current != before)
            && has_authority(&f, &host).await?.is_some())
        .then_some(()))
    })
    .await?;
    within("the journaled inspect answer", || async {
        Ok((inspected().await? == "succeeded").then_some(()))
    })
    .await?;
    assert_eq!(placement_state(&f, placement_id).await?, "running");
    assert!(!placement::reported_gone(&f.database, placement_id, "inspect").await?);
    assert_eq!(allocation_states(&f, placement_id).await?, ["committed"]);
    assert_eq!(
        *runtime
            .operations
            .lock()
            .map_err(|_| anyhow::anyhow!("poisoned"))?,
        ["prepare_environment", "start_runner", "inspect"]
    );

    let _ = machine.stop.send(());
    assert_eq!(machine.running.await??, Stop::Shutdown);
    Ok(())
}

/// Work isn't left waiting on a machine without authority: a job any Linux
/// machine could run goes to the platform whose machine can take it, not
/// simply the pool's first Linux platform.
#[tokio::test]
async fn queued_work_goes_to_a_platform_with_an_authorized_machine() -> Result<()> {
    use gridops_core::fleet::targets::{choose_platform, pool_profiles};
    let f = Fixture::new().await?;
    seed_pool(&f).await?;
    // The pool's first platform is Linux x64, whose machine is away; the
    // machine here offers Linux arm64.
    let machine = active_machine_on(
        &f,
        &f.origin,
        Arc::new(FakeDocker::default()),
        json!([
            {"runtimeKind": "docker", "executionOs": "linux", "architecture": "x64", "image": "runner:fixture"},
            {"runtimeKind": "docker", "executionOs": "linux", "architecture": "arm64", "image": "runner:fixture"},
        ]),
    )
    .await?;
    sqlx::raw_sql(
        "UPDATE runner_pools SET autoscaling_enabled=1,paused=0 WHERE id='fleet-pool';
         INSERT INTO workflow_runs (id,repository_id,workflow_name,run_number,event,status,head_sha,html_url,github_created_at,github_updated_at,created_at,updated_at)
           VALUES (80,10,'CI',8,'push','queued','abc','https://github.com/octo-org/gridops/actions/runs/80',1,1,1,1);
         INSERT INTO workflow_jobs (id,run_id,name,status,labels,html_url,created_at,updated_at)
           VALUES (800,80,'build','queued','[\"self-hosted\",\"linux\"]','https://github.com/octo-org/gridops/actions/runs/80/job/800',1,1);",
    )
    .execute(&f.database)
    .await?;
    let profiles = pool_profiles(&f.database, "fleet-pool").await?;
    let configured = ["self-hosted".to_owned()];
    let choose = || choose_platform(&f.database, "fleet-pool", &configured, 1, &profiles);
    let (chosen, behind) = choose().await?.context("platform")?;
    assert_eq!(
        (chosen.id.as_str(), behind),
        (machine.profile_id.as_str(), true)
    );

    // With no machine able to take it anywhere, the job counts for the first
    // platform that can run it, as before.
    let _ = machine.stop.send(());
    assert_eq!(machine.running.await??, Stop::Shutdown);
    sqlx::query("UPDATE fleet_hosts SET authority_expires_at=NULL")
        .execute(&f.database)
        .await?;
    let (chosen, behind) = choose().await?.context("platform")?;
    assert_eq!(
        chosen.input.architecture,
        gridops_core::fleet::Architecture::X64
    );
    assert!(behind);
    Ok(())
}

/// A platform chosen for one repository's jobs doesn't take another's. With
/// long-waiting jobs pinned to x64 and a new job any Linux machine runs, x64
/// goes first, but its runners go only to the x64 repository: the other job
/// is arm64's, and an x64 runner for it would wait on the x64 machine while
/// the arm64 one sat idle (homelab, 2026-10-16).
#[tokio::test]
async fn a_platform_takes_only_the_jobs_counted_for_it() -> Result<()> {
    use gridops_core::fleet::targets::{choose_platform, platform_jobs, pool_profiles};
    let f = Fixture::new().await?;
    seed_pool(&f).await?;
    sqlx::raw_sql(
        "INSERT INTO repositories (id,installation_id,owner,name,full_name,private,default_branch,html_url,last_synced_at,created_at,updated_at)
           VALUES (11,1,'octo-org','sift','octo-org/sift',0,'main','https://github.com/octo-org/sift',1,1,1);
         INSERT INTO runner_pool_repositories (pool_id,repository_id,created_at) VALUES ('fleet-pool',11,1);",
    )
    .execute(&f.database)
    .await?;
    let machine = active_machine_on(
        &f,
        &f.origin,
        Arc::new(FakeDocker::default()),
        json!([
            {"runtimeKind": "docker", "executionOs": "linux", "architecture": "arm64", "image": "runner:fixture"},
            {"runtimeKind": "docker", "executionOs": "linux", "architecture": "x64", "image": "runner:fixture"},
        ]),
    )
    .await?;
    sqlx::raw_sql(
        "UPDATE runner_pools SET autoscaling_enabled=1,paused=0 WHERE id='fleet-pool';
         INSERT INTO workflow_runs (id,repository_id,workflow_name,run_number,event,status,head_sha,html_url,github_created_at,github_updated_at,created_at,updated_at)
           VALUES (80,10,'CI',8,'push','queued','abc','https://github.com/octo-org/gridops/actions/runs/80',1,1,1,1),
                  (81,11,'CI',9,'push','queued','def','https://github.com/octo-org/sift/actions/runs/81',1,1,1,1);
         INSERT INTO workflow_jobs (id,run_id,name,status,labels,html_url,created_at,updated_at)
           VALUES (800,80,'build','queued','[\"self-hosted\",\"linux\"]','https://github.com/octo-org/gridops/actions/runs/80/job/800',
                   CAST(strftime('%s','now') AS INTEGER)*1000,1),
                  (810,81,'check','queued','[\"self-hosted\",\"Linux\",\"X64\"]','https://github.com/octo-org/sift/actions/runs/81/job/810',1,1),
                  (811,81,'coverage','queued','[\"self-hosted\",\"Linux\",\"X64\"]','https://github.com/octo-org/sift/actions/runs/81/job/811',1,1);",
    )
    .execute(&f.database)
    .await?;
    let profiles = pool_profiles(&f.database, "fleet-pool").await?;
    let configured = ["self-hosted".to_owned()];
    let (chosen, behind) = choose_platform(&f.database, "fleet-pool", &configured, 1, &profiles)
        .await?
        .context("platform")?;
    assert_eq!(
        (chosen.input.architecture, behind),
        (gridops_core::fleet::Architecture::X64, true)
    );
    assert_ne!(chosen.id, machine.profile_id);
    let repositories = |profile: String| {
        let (database, profiles, configured) = (&f.database, &profiles, &configured);
        async move {
            Ok::<_, anyhow::Error>(
                platform_jobs(database, "fleet-pool", configured, profiles, &profile)
                    .await?
                    .into_iter()
                    .map(|job| job.repository_id)
                    .collect::<Vec<_>>(),
            )
        }
    };
    assert_eq!(repositories(chosen.id.clone()).await?, [11, 11]);
    assert_eq!(repositories(machine.profile_id.clone()).await?, [10]);
    Ok(())
}

/// When the agent can't settle a placement itself, an administrator can: the
/// machine shows as blocked, and repairing releases the unconfirmed start on
/// their word, with an audit entry, so the machine takes work again.
#[tokio::test]
async fn an_administrator_repairs_a_placement_the_agent_cannot_confirm() -> Result<()> {
    let f = Fixture::new().await?;
    seed_pool(&f).await?;
    let proxy = Proxy::start(&f.origin).await?;
    let runtime = Arc::new(FakeDocker::default());
    let machine = active_machine(&f, &proxy.origin, Arc::clone(&runtime)).await?;
    let host = machine.host.to_string();
    let workload = Uuid::new_v4();
    let placement_id = prepared_placement(&f, &machine, workload).await?;

    // The start's result never gets through, and its deadline passes. The
    // agent must have run it: a start still in the API's outbox at its
    // deadline is cancelled, not held uncertain.
    proxy.faults.refuse_results.store(true, Ordering::SeqCst);
    let issued = tokio::time::Instant::now();
    issue_start(&f, placement_id, workload, 7_000).await?;
    within("the start to run", || async {
        Ok(runtime
            .operations
            .lock()
            .map_err(|_| anyhow::anyhow!("poisoned"))?
            .contains(&"start_runner")
            .then_some(()))
    })
    .await?;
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
    assert_eq!(placement_state(&f, placement_id).await?, "uncertain");

    let get = |path: String| f.client.get(f.url(&path)).header(header::COOKIE, &f.cookie);
    let listed: Value = get(format!("/hosts/{host}/unconfirmed"))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let item = &listed["items"][0];
    assert_eq!(item["placementId"], placement_id.to_string());
    assert_eq!(item["repair"], "release");
    assert_eq!(item["command"]["kind"], "start_runner");
    assert_eq!(item["command"]["interrupted"], false);
    let queue: Value = get("/pools/fleet-pool/queue".to_owned())
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(queue["blockedHosts"][0]["hostId"], host);
    assert_eq!(queue["blockedHosts"][0]["unconfirmed"], 1);

    let repair = || {
        f.admin_post(&format!("/hosts/{host}/unconfirmed/repair"))
            .json(&json!({"placementIds": [placement_id]}))
    };
    sqlx::query("UPDATE users SET role='member' WHERE id='fleet-user'")
        .execute(&f.database)
        .await?;
    error(repair().send().await?, StatusCode::FORBIDDEN, "forbidden").await?;
    sqlx::query("UPDATE users SET role='admin' WHERE id='fleet-user'")
        .execute(&f.database)
        .await?;
    let repaired: Value = repair().send().await?.error_for_status()?.json().await?;
    assert_eq!(repaired["repaired"], json!([placement_id]));
    assert_eq!(placement_state(&f, placement_id).await?, "failed");
    let failure = the_failure(&f, placement_id, "operator_released").await?;
    assert_eq!(failure["cancelled_commands"], json!(["start_runner"]));
    assert_eq!(allocation_states(&f, placement_id).await?, ["released"]);
    let audit: String = sqlx::query_scalar(
        "SELECT metadata FROM audit_events WHERE action='fleet.placement.repaired' AND target_id=?",
    )
    .bind(placement_id.to_string())
    .fetch_one(&f.database)
    .await?;
    assert_eq!(
        serde_json::from_str::<Value>(&audit)?,
        json!({"repair": "release", "cancelled": ["start_runner"]})
    );
    // Repeating it changes nothing.
    let again: Value = repair().send().await?.error_for_status()?.json().await?;
    assert_eq!(again["repaired"], json!([]));
    assert_eq!(failure_events(&f, placement_id).await?.len(), 1);

    // The agent's late answer can't undo the repair, and the machine works.
    proxy.faults.refuse_results.store(false, Ordering::SeqCst);
    within("work authority", || has_authority(&f, &host)).await?;
    assert_eq!(placement_state(&f, placement_id).await?, "failed");

    let _ = machine.stop.send(());
    assert_eq!(machine.running.await??, Stop::Shutdown);
    Ok(())
}

/// A start that was queued for one agent session can't be delivered once that
/// session is gone. Each way of losing it fails the placement with the reason
/// it actually happened, so an operator can tell a dropped session from a
/// re-enrolled machine.
async fn start_stranded(change: &str, reason: &str, session: Option<&str>) -> Result<()> {
    let f = Fixture::new().await?;
    seed_pool(&f).await?;
    let runtime = Arc::new(FakeDocker::default());
    let machine = active_machine(&f, &f.origin, Arc::clone(&runtime)).await?;
    let host = machine.host.to_string();
    let workload = Uuid::new_v4();
    let placement_id = prepared_placement(&f, &machine, workload).await?;
    // The agent goes away before it can take the start.
    machine.running.abort();
    issue_start(&f, placement_id, workload, 30_000).await?;
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE fleet_hosts SET {change} WHERE id=?"
    )))
    .bind(&host)
    .execute(&f.database)
    .await?;
    // The next poll for the host sweeps the commands that can't be delivered.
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
    assert_eq!(placement_state(&f, placement_id).await?, "failed");
    let failure = the_failure(&f, placement_id, reason).await?;
    assert_eq!(failure["command_kind"], "start_runner");
    assert_eq!(failure["delivered"], false);
    if let Some(session) = session {
        assert_eq!(failure["session"], session);
    }
    assert_eq!(allocation_states(&f, placement_id).await?, ["released"]);
    Ok(())
}

#[tokio::test]
async fn a_start_for_an_ended_session_fails_as_a_lost_session() -> Result<()> {
    start_stranded("agent_session_id=NULL", "agent_session_lost", Some("ended")).await
}

#[tokio::test]
async fn a_start_for_a_replaced_session_fails_as_a_lost_session() -> Result<()> {
    start_stranded(
        "agent_session_id='11111111-1111-4111-8111-111111111111'",
        "agent_session_lost",
        Some("replaced"),
    )
    .await
}

/// The 2026-11-05 host lockout: the machine rebooted with a start still in
/// the API's outbox, never delivered, and its placement was already counted
/// uncertain. An uncertain placement then withheld work authority (it
/// withholds only new work since #316); without authority the agent never
/// polled; and only a poll swept commands that can't be delivered, so the
/// start stayed pending and the machine took no work for twelve days.
/// Heartbeats now sweep them too, so the machine recovers by itself.
#[tokio::test]
async fn a_machine_back_with_an_undelivered_start_on_an_uncertain_placement_works_again()
-> Result<()> {
    let f = Fixture::new().await?;
    seed_pool(&f).await?;
    let runtime = Arc::new(FakeDocker::default());
    let machine = active_machine(&f, &f.origin, Arc::clone(&runtime)).await?;
    let host = machine.host.to_string();
    let workload = Uuid::new_v4();
    let placement_id = prepared_placement(&f, &machine, workload).await?;
    let session = agent_session(&f, &host).await?;
    // The machine goes down before it can take the start.
    machine.running.abort();
    issue_start(&f, placement_id, workload, 30_000).await?;
    sqlx::query("UPDATE workload_placements SET state='uncertain' WHERE id=?")
        .bind(placement_id.to_string())
        .execute(&f.database)
        .await?;

    let restarted = Arc::new(FakeDocker::default());
    let (stop, running) = run(supervisor(
        &f.origin,
        machine.journal.clone(),
        Arc::clone(&restarted),
    )?);
    within("a new session", || async {
        Ok((agent_session(&f, &host).await? != session).then_some(()))
    })
    .await?;
    within("the stranded start to settle", || async {
        Ok((placement_state(&f, placement_id).await? == "failed").then_some(()))
    })
    .await?;
    assert_eq!(start_command(&f, placement_id).await?.0, "cancelled");
    let failure = the_failure(&f, placement_id, "agent_session_lost").await?;
    assert_eq!(failure["command_kind"], "start_runner");
    assert_eq!(failure["delivered"], false);
    assert_eq!(failure["session"], "replaced");
    assert_eq!(allocation_states(&f, placement_id).await?, ["released"]);
    within("work authority", || has_authority(&f, &host)).await?;
    assert_eq!(starts(&restarted)?, 0);

    let _ = stop.send(());
    assert_eq!(running.await??, Stop::Shutdown);
    Ok(())
}

/// The machine's read groups the last day's failures by reason, newest group
/// first, and counts the last hour on its own.
#[tokio::test]
async fn a_machines_read_groups_recent_failures_and_counts_the_last_hour() -> Result<()> {
    let f = Fixture::new().await?;
    seed_pool(&f).await?;
    let runtime = Arc::new(FakeDocker::default());
    let machine = active_machine(&f, &f.origin, Arc::clone(&runtime)).await?;
    let host = machine.host.to_string();
    let placement_id = admitted_placement(&f, &machine, Uuid::new_v4()).await?;
    let now = gridops_core::now_millis();
    let minute = 60_000;
    let events = [
        ("agent_reported", "Image missing.", now - 90 * minute),
        ("agent_reported", "Image still missing.", now - 30 * minute),
        ("agent_reported", "Image missing again.", now - 10 * minute),
        ("agent_session_lost", "Session dropped.", now - 5 * minute),
        (
            "start_deadline_expired",
            "Too old to list.",
            now - 25 * 60 * minute,
        ),
        (
            "a_reason_from_the_future",
            "Unknown code.",
            now - 20 * minute,
        ),
    ];
    for (reason, message, at) in events {
        sqlx::query(
            "INSERT INTO fleet_events (id,host_id,placement_id,target_id,kind,detail_json,created_at)
             SELECT ?,host_id,id,target_id,'placement_failed',?,? FROM workload_placements WHERE id=?",
        )
        .bind(Uuid::new_v4().to_string())
        .bind(json!({"reason": reason, "message": message}).to_string())
        .bind(at)
        .bind(placement_id.to_string())
        .execute(&f.database)
        .await?;
    }
    let detail: Value = f
        .client
        .get(f.url(&format!("/hosts/{host}")))
        .header(header::COOKIE, &f.cookie)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    // Four events fall inside the hour: those 30, 20, 10 and 5 minutes old.
    assert_eq!(detail["item"]["failedPlacementsLastHour"], 4);
    let recent: Vec<(String, i64, String)> = detail["item"]["recentPlacementFailures"]
        .as_array()
        .context("failures")?
        .iter()
        .map(|group| {
            Ok((
                group["reason"].as_str().context("reason")?.to_owned(),
                group["count"].as_i64().context("count")?,
                group["message"].as_str().context("message")?.to_owned(),
            ))
        })
        .collect::<Result<_>>()?;
    assert_eq!(
        recent,
        [
            (
                "agent_session_lost".to_owned(),
                1,
                "Session dropped.".to_owned()
            ),
            (
                "agent_reported".to_owned(),
                3,
                "Image missing again.".to_owned()
            ),
            ("unknown".to_owned(), 1, "Unknown code.".to_owned()),
        ]
    );

    let _ = machine.stop.send(());
    assert_eq!(machine.running.await??, Stop::Shutdown);
    Ok(())
}
