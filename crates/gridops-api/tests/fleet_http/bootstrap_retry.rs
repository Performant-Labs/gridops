//! #339: a start's registration material is fetched again while `GridOps`'s
//! own API can't answer, and a fetch that never gets through is reported as
//! the control plane's failure, not the machine's.
//!
//! On 2026-12-11 the API answered `/bootstrap` with 503 while admission held
//! the database's write lock. The agent gave up after one try and dispatched
//! the start with no material, which failed it as a permanent
//! `configuration` error: the server did not retry the runner, and the pool
//! had to make another. Now the agent retries a 5xx with a 1 s back-off that
//! doubles up to 4 s while at least 8 s of the start's deadline remain. A
//! fetch that never gets through fails the start as `control_plane`,
//! retryable, which the server retries and the machine's start gate never
//! counts. A 4xx is final at once.
//!
//! The real agent reaches the API binary through the recovery proxy, which
//! answers the requests a test picks with a status and records every request
//! it answers.

use std::{
    io,
    sync::{Arc, Mutex, PoisonError, atomic::Ordering},
};

use gridops_core::fleet::{
    FleetService, Principal,
    ids::PlacementId,
    retry::{self, RetryOutcome},
};

use super::{
    placement::{
        FakeDocker, Machine, active_machine, issue_start, placement_state, prepared_placement,
        seed_pool,
    },
    recovery::{Proxy, Seen, within},
    *,
};

/// The back-off between fetches, in milliseconds: 1 s, doubling, at most 4 s.
const BACKOFF_MILLIS: [i64; 4] = [1_000, 2_000, 4_000, 4_000];

/// No fetch begins with less than this left before the start's deadline, so
/// the start itself has room to run.
const ROOM_FOR_THE_START_MILLIS: i64 = 8_000;

/// Allowed for scheduling and the proxy's own hop, either way.
const SLACK_MILLIS: i64 = 500;

/// The `placement_failed` events recorded for the placement, oldest first.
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

/// The placement's one recorded failure.
async fn the_failure(f: &Fixture, placement: PlacementId) -> Result<Value> {
    let mut events = failure_events(f, placement).await?;
    assert_eq!(events.len(), 1, "one placement_failed event: {events:?}");
    Ok(events.remove(0))
}

async fn wait_until_failed(f: &Fixture, placement: PlacementId) -> Result<()> {
    within("the start to fail", || async {
        Ok((placement_state(f, placement).await? == "failed").then_some(()))
    })
    .await
}

/// The placement's start command: its state and deadline (ms).
async fn start_command(f: &Fixture, placement: PlacementId) -> Result<(String, i64)> {
    Ok(sqlx::query_as(
        "SELECT state,deadline_at FROM host_commands WHERE placement_id=? AND kind='start_runner'",
    )
    .bind(placement.to_string())
    .fetch_one(&f.database)
    .await?)
}

/// Milliseconds between consecutive fetches, as the proxy saw them arrive.
fn gaps(fetches: &[Seen]) -> Vec<i64> {
    fetches
        .windows(2)
        .map(|pair| pair[1].at_millis - pair[0].at_millis)
        .collect()
}

fn statuses(fetches: &[Seen]) -> Vec<u16> {
    fetches.iter().map(|seen| seen.status.as_u16()).collect()
}

/// An active machine whose agent reaches the API through a proxy.
async fn proxied_machine(f: &Fixture) -> Result<(Proxy, Arc<FakeDocker>, Machine)> {
    seed_pool(f).await?;
    let proxy = Proxy::start(&f.origin).await?;
    let runtime = Arc::new(FakeDocker::default());
    let machine = active_machine(f, &proxy.origin, Arc::clone(&runtime)).await?;
    Ok((proxy, runtime, machine))
}

/// The agent's own log lines, captured for the test's thread. The tests run
/// on a current-thread runtime, so the agent's tasks log on it too.
///
/// One global subscriber writes each line to the capture of the thread that
/// logged it. A per-test `set_default` misses events when other tests run at
/// once: their threads register the agent's callsites with no subscriber
/// interested, and the cached interest can then drop this test's events.
#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

std::thread_local! {
    static CAPTURE: std::cell::RefCell<Option<Captured>> = const { std::cell::RefCell::new(None) };
}

/// Writes to the logging thread's capture, if it has one.
struct ThreadCapture;

impl io::Write for ThreadCapture {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        CAPTURE.with(|capture| {
            if let Some(captured) = capture.borrow().as_ref() {
                captured
                    .0
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .extend_from_slice(buf);
            }
        });
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Captured {
    /// Captures this thread's log lines at INFO and above from now on.
    fn start() -> Self {
        static GLOBAL: std::sync::Once = std::sync::Once::new();
        GLOBAL.call_once(|| {
            let subscriber = tracing_subscriber::fmt()
                .with_max_level(tracing::Level::INFO)
                .with_ansi(false)
                .with_writer(|| ThreadCapture)
                .finish();
            // Not `try_init`, which would also claim the `log` crate's logger.
            let _ = tracing::subscriber::set_global_default(subscriber);
        });
        let captured = Self::default();
        CAPTURE.with(|capture| *capture.borrow_mut() = Some(captured.clone()));
        captured
    }

    /// The agent's lines at `level` (` INFO `, ` WARN `) that speak of the
    /// registration material.
    fn about_registration(&self, level: &str) -> Vec<String> {
        String::from_utf8_lossy(&self.0.lock().unwrap_or_else(PoisonError::into_inner))
            .lines()
            .filter(|line| {
                line.contains(level)
                    && line.contains("gridops_host_agent")
                    && line.to_ascii_lowercase().contains("registration")
            })
            .map(str::to_owned)
            .collect()
    }
}

/// Acceptance 1: two 503s, then the material. The start runs with no failure
/// recorded, and the agent waited 1 s, then 2 s, between its fetches.
#[tokio::test]
async fn a_bootstrap_fetch_answered_503_twice_then_the_material_starts_the_runner() -> Result<()> {
    let f = Fixture::new().await?;
    let (proxy, runtime, machine) = proxied_machine(&f).await?;
    let workload = Uuid::new_v4();
    let placement = prepared_placement(&f, &machine, workload).await?;

    proxy
        .faults
        .fail("/bootstrap", StatusCode::SERVICE_UNAVAILABLE, 2);
    issue_start(&f, placement, workload, 30_000).await?;
    let settled = within("the start to settle", || async {
        let state = placement_state(&f, placement).await?;
        Ok(matches!(state.as_str(), "running" | "failed").then_some(state))
    })
    .await?;
    assert_eq!(
        settled,
        "running",
        "the start must run once the material comes through: {:?}",
        failure_events(&f, placement).await?
    );

    let fetches = proxy.faults.seen("/bootstrap");
    assert_eq!(statuses(&fetches), [503, 503, 200], "fetches");
    let gaps = gaps(&fetches);
    assert!(
        gaps[0] >= BACKOFF_MILLIS[0] - 100 && gaps[1] >= BACKOFF_MILLIS[1] - 200,
        "the agent must back off 1 s, then 2 s: {gaps:?}"
    );
    assert!(
        failure_events(&f, placement).await?.is_empty(),
        "a start whose material came through on a retry must record no failure"
    );
    let bootstraps = runtime
        .bootstraps
        .lock()
        .map_err(|_| anyhow::anyhow!("poisoned"))?
        .clone();
    assert_eq!(bootstraps.len(), 1, "the runtime gets the material once");
    assert!(
        bootstraps[0].contains("one-time-jit"),
        "the material itself"
    );
    assert_eq!(start_command(&f, placement).await?.0, "succeeded");

    let _ = machine.stop.send(());
    assert_eq!(
        machine.running.await??,
        gridops_host_agent::supervisor::Stop::Shutdown
    );
    Ok(())
}

/// Acceptance 2 and the back-off rules: a fetch answered 503 every time is
/// retried 1 s, 2 s, 4 s, 4 s apart while at least 8 s of the start's
/// deadline remain, then the start fails before its deadline as
/// `control_plane`, retryable. Each retry is logged at INFO and the final
/// failure once at WARN. The server retries the placement.
#[tokio::test]
async fn a_bootstrap_fetch_failing_until_the_deadline_fails_the_start_as_control_plane_and_is_retried()
-> Result<()> {
    let log = Captured::start();
    let f = Fixture::new().await?;
    let (proxy, _runtime, machine) = proxied_machine(&f).await?;
    let workload = Uuid::new_v4();
    let placement = prepared_placement(&f, &machine, workload).await?;

    proxy
        .faults
        .fail("/bootstrap", StatusCode::SERVICE_UNAVAILABLE, usize::MAX);
    // 21 s: fetches at about 0, 1, 3, 7 and 11 s leave 8 s or more; one at
    // 15 s would not.
    issue_start(&f, placement, workload, 21_000).await?;
    wait_until_failed(&f, placement).await?;
    let (state, deadline) = start_command(&f, placement).await?;

    let fetches = proxy.faults.seen("/bootstrap");
    assert!(
        fetches
            .iter()
            .all(|seen| seen.status == StatusCode::SERVICE_UNAVAILABLE),
        "{:?}",
        statuses(&fetches)
    );
    assert!(
        fetches.len() >= 5,
        "with 21 s allowed the agent must fetch 5 times (0, 1, 3, 7, 11 s), not {}: gaps {:?}",
        fetches.len(),
        gaps(&fetches)
    );
    let gaps = gaps(&fetches);
    for (index, gap) in gaps.iter().enumerate() {
        let expected = BACKOFF_MILLIS[index.min(BACKOFF_MILLIS.len() - 1)];
        assert!(
            *gap >= expected - expected / 10 && *gap <= expected + 1_000,
            "gap {index} must be about {expected} ms (1 s doubling, at most 4 s): {gaps:?}"
        );
    }
    for seen in &fetches {
        assert!(
            seen.at_millis <= deadline - ROOM_FOR_THE_START_MILLIS + SLACK_MILLIS,
            "a fetch began {} ms before the deadline; none may begin with less than 8 s left",
            deadline - seen.at_millis
        );
    }
    let last = fetches.last().context("a fetch")?;
    assert!(
        last.at_millis + BACKOFF_MILLIS[3] > deadline - ROOM_FOR_THE_START_MILLIS - SLACK_MILLIS,
        "the agent stopped retrying while another fetch still had 8 s of room"
    );

    // The agent answered in time, as the control plane's failure.
    assert_eq!(
        state, "failed",
        "the start's result arrived before its deadline"
    );
    let failure = the_failure(&f, placement).await?;
    assert_eq!(failure["reason"], "agent_reported", "{failure}");
    assert_eq!(failure["command_kind"], "start_runner", "{failure}");
    assert_eq!(failure["agent_code"], "control_plane", "{failure}");
    assert_eq!(failure["retryable"], true, "{failure}");

    let retries = log.about_registration(" INFO ");
    let warnings = log.about_registration(" WARN ");
    assert!(
        retries.len() >= fetches.len() - 1,
        "each retry of the fetch is logged at INFO: {retries:#?}"
    );
    assert_eq!(
        warnings.len(),
        1,
        "the final failure is logged once at WARN: {warnings:#?}"
    );

    // The server retries the placement.
    let RetryOutcome::Retried(retried) = retry::retry_failed_start(&f.database, placement).await?
    else {
        bail!("a start failed by the control plane must be retried");
    };
    assert_eq!(retried.attempt, 2);

    let _ = machine.stop.send(());
    assert_eq!(
        machine.running.await??,
        gridops_host_agent::supervisor::Stop::Shutdown
    );
    Ok(())
}

/// Acceptance 3: a 4xx is final at once, whether the API refuses the
/// reference (404, with its error body: the material is gone) or something
/// answers 403 with no body. One fetch each, a non-retryable failure, and
/// never `control_plane`.
#[tokio::test]
async fn a_bootstrap_fetch_refused_with_a_4xx_is_not_retried() -> Result<()> {
    let f = Fixture::new().await?;
    let (proxy, _runtime, machine) = proxied_machine(&f).await?;

    // 403 with no body.
    let workload = Uuid::new_v4();
    let forbidden = prepared_placement(&f, &machine, workload).await?;
    proxy
        .faults
        .fail("/bootstrap", StatusCode::FORBIDDEN, usize::MAX);
    issue_start(&f, forbidden, workload, 30_000).await?;
    wait_until_failed(&f, forbidden).await?;
    assert_eq!(
        statuses(&proxy.faults.seen("/bootstrap")),
        [403],
        "a 403 must not be fetched again"
    );
    let failure = the_failure(&f, forbidden).await?;
    assert_eq!(failure["retryable"], false, "{failure}");
    assert_ne!(failure["agent_code"], "control_plane", "{failure}");
    proxy.faults.heal("/bootstrap");

    // 404 from the API itself: the material was erased before the fetch.
    let workload = Uuid::new_v4();
    let gone = prepared_placement(&f, &machine, workload).await?;
    proxy.faults.hold_bootstrap.store(true, Ordering::SeqCst);
    issue_start(&f, gone, workload, 30_000).await?;
    within("the start to reach the agent", || async {
        Ok((start_command(&f, gone).await?.0 == "delivered").then_some(()))
    })
    .await?;
    sqlx::query("UPDATE fleet_bootstrap_material SET sealed=NULL,erased_at=? WHERE placement_id=?")
        .bind(gridops_core::now_millis())
        .bind(gone.to_string())
        .execute(&f.database)
        .await?;
    proxy.faults.hold_bootstrap.store(false, Ordering::SeqCst);
    wait_until_failed(&f, gone).await?;
    assert_eq!(
        statuses(&proxy.faults.seen("/bootstrap")),
        [403, 404],
        "a 404 must not be fetched again"
    );
    let failure = the_failure(&f, gone).await?;
    assert_eq!(failure["retryable"], false, "{failure}");
    assert_ne!(failure["agent_code"], "control_plane", "{failure}");

    let _ = machine.stop.send(());
    assert_eq!(
        machine.running.await??,
        gridops_host_agent::supervisor::Stop::Shutdown
    );
    Ok(())
}

/// A `/bootstrap` the API sits on without answering. The client's own
/// timeout (30 s) is as long as a production start's deadline, so a hung
/// fetch would otherwise take the whole deadline and end as `deadline`, which
/// counts against the machine. The agent cuts the fetch 8 s before the
/// deadline and answers in time, as the control plane's failure.
#[tokio::test]
async fn a_bootstrap_fetch_that_hangs_fails_the_start_as_control_plane_before_its_deadline()
-> Result<()> {
    let f = Fixture::new().await?;
    let (proxy, _runtime, machine) = proxied_machine(&f).await?;
    let workload = Uuid::new_v4();
    let placement = prepared_placement(&f, &machine, workload).await?;

    proxy.faults.hold_bootstrap.store(true, Ordering::SeqCst);
    // A production start's deadline.
    issue_start(&f, placement, workload, 30_000).await?;
    wait_until_failed(&f, placement).await?;
    let (state, _deadline) = start_command(&f, placement).await?;
    proxy.faults.hold_bootstrap.store(false, Ordering::SeqCst);

    assert_eq!(
        state, "failed",
        "the start's result arrived before its deadline, not as an uncertain start"
    );
    let failure = the_failure(&f, placement).await?;
    assert_eq!(failure["reason"], "agent_reported", "{failure}");
    assert_eq!(failure["agent_code"], "control_plane", "{failure}");
    assert_eq!(failure["retryable"], true, "{failure}");

    let _ = machine.stop.send(());
    assert_eq!(
        machine.running.await??,
        gridops_host_agent::supervisor::Stop::Shutdown
    );
    Ok(())
}

/// Acceptance 6: three starts on one machine fail because `/bootstrap`
/// answers 503 throughout. The machine's start gate stays open, each start
/// is retried, and admission places the three replacements on that machine,
/// the only one there is.
#[tokio::test]
async fn three_bootstrap_outages_on_one_machine_leave_its_start_gate_open_and_each_start_is_retried()
-> Result<()> {
    let f = Fixture::new().await?;
    let (proxy, _runtime, machine) = proxied_machine(&f).await?;
    let host = machine.host.to_string();
    // Room for the three runners and their three replacements at once.
    sqlx::query(
        "UPDATE host_resource_domains SET cpu_millis=8000,revision=revision+1
          WHERE host_id=? AND parent_domain_id IS NULL",
    )
    .bind(&host)
    .execute(&f.database)
    .await?;

    proxy
        .faults
        .fail("/bootstrap", StatusCode::SERVICE_UNAVAILABLE, usize::MAX);
    let mut failed = Vec::new();
    for _ in 0..3 {
        let workload = Uuid::new_v4();
        let placement = prepared_placement(&f, &machine, workload).await?;
        // 10 s: one fetch, one retry, then the start fails.
        issue_start(&f, placement, workload, 10_000).await?;
        wait_until_failed(&f, placement).await?;
        let failure = the_failure(&f, placement).await?;
        assert_eq!(failure["agent_code"], "control_plane", "{failure}");
        assert_eq!(failure["retryable"], true, "{failure}");
        failed.push(placement);
    }

    let read: Value = f
        .client
        .get(f.url(&format!("/hosts/{host}")))
        .header(header::COOKIE, &f.cookie)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(
        read["item"]["startGate"],
        Value::Null,
        "the control plane's failures must not set the machine aside"
    );

    let mut replacements = Vec::new();
    for placement in failed {
        let RetryOutcome::Retried(retried) =
            retry::retry_failed_start(&f.database, placement).await?
        else {
            bail!("a start failed by the control plane must be retried");
        };
        assert_eq!(retried.attempt, 2);
        replacements.push(retried.runner_id);
    }
    proxy.faults.heal("/bootstrap");
    sqlx::query("UPDATE runner_pools SET max_count=max_count+3 WHERE id='fleet-pool'")
        .execute(&f.database)
        .await?;
    FleetService::new(f.database.clone())
        .admit_queued(&Principal::Reconciler, 10)
        .await?;
    for runner in &replacements {
        let placed: Option<(String,)> =
            sqlx::query_as("SELECT host_id FROM workload_placements WHERE workload_id=?")
                .bind(runner)
                .fetch_optional(&f.database)
                .await?;
        let reason: Option<String> =
            sqlx::query_scalar("SELECT reason_code FROM workload_intents WHERE workload_id=?")
                .bind(runner)
                .fetch_optional(&f.database)
                .await?
                .flatten();
        assert_eq!(
            placed.map(|(host,)| host).as_deref(),
            Some(host.as_str()),
            "the replacement {runner} must be placed on the machine (waiting: {reason:?})"
        );
    }

    let _ = machine.stop.send(());
    assert_eq!(
        machine.running.await??,
        gridops_host_agent::supervisor::Stop::Shutdown
    );
    Ok(())
}
