//! #413: the record of runner starts, and what counts as one: a runner being
//! prepared or started, and a job picked up. (A job's fetch through the Git
//! cache is in `git_cache/proxy/starts_tests.rs`.)
//!
//! `quiet(window)` says that nothing is being started and that nothing was
//! within the last `window`. So "something happened since `began`" is
//! `!quiet(began.elapsed())`, which needs no waiting for a window to pass.

use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, ensure};
use gridops_core::fleet::{
    ids::Generation,
    protocol::{
        agent::{AgentCommandEnvelope, AgentOperation, CommandScope, ExpectedAgentSession},
        outcomes::{CommandOutcome, FailureCode, SuccessEvidence},
        primitives::WireTimestamp,
    },
};
use serde_json::{Value, json};

#[allow(unused_imports)]
use self::scaffold::{Starts, starts};
use super::JobLines;
use crate::{
    dispatch::{Dispatcher, Trust},
    helper::{HelperRequest, HelperResponse, RuntimeHelper},
    journal::Journal,
};

/// What the tests need of `activity` before #413 is there: a record that knows
/// nothing, so every moment is quiet. The macros below take `activity`'s own
/// items as soon as they exist. Removed at Phase 6.
pub(crate) mod scaffold {
    #![allow(dead_code)]
    #[derive(Default)]
    pub(crate) struct Starts;
    pub(crate) struct Starting;
    impl Drop for Starting {
        fn drop(&mut self) {}
    }
    impl Starts {
        #[allow(clippy::unused_self)]
        pub(crate) fn begin(&self) -> Starting {
            Starting
        }
        #[allow(clippy::unused_self)]
        pub(crate) fn happened(&self) {}
        #[allow(clippy::unused_self)]
        pub(crate) fn quiet(&self, _window: std::time::Duration) -> bool {
            true
        }
    }
    pub(crate) fn starts() -> &'static Starts {
        &Starts
    }
}

/// A record of its own, which no other test writes to.
macro_rules! new_starts {
    () => {{
        #[allow(unused_imports, clippy::wildcard_imports)]
        use $crate::activity::*;
        Starts::default()
    }};
}
/// The process's record, which the agent writes to.
macro_rules! process_starts {
    () => {{
        #[allow(unused_imports, clippy::wildcard_imports)]
        use $crate::activity::*;
        starts()
    }};
}
pub(crate) use {new_starts, process_starts};

/// Held by each test that reads or writes the process's record: the tests of
/// one binary share it.
pub(crate) static ONE_AT_A_TIME: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Longer than the time between two readings of the clock.
pub(crate) const MOMENT: Duration = Duration::from_millis(50);

/// The quiet source of the Git cache's upkeep: never quiet while anything is
/// being started, and its end, not its beginning, starts the window. An event
/// starts it too.
#[test]
fn a_start_under_way_is_never_quiet_and_its_end_starts_the_window() -> Result<()> {
    let hour = Duration::from_hours(1);
    let starts = new_starts!();
    ensure!(starts.quiet(hour), "a new record is not quiet");

    let first = starts.begin();
    let second = starts.begin();
    ensure!(!starts.quiet(Duration::ZERO), "quiet with two under way");
    drop(first);
    ensure!(!starts.quiet(Duration::ZERO), "quiet with one under way");

    let began = Instant::now();
    std::thread::sleep(MOMENT);
    drop(second);
    ensure!(starts.quiet(Duration::ZERO), "busy with none under way");
    ensure!(
        !starts.quiet(began.elapsed()),
        "the end of a start does not start the window"
    );
    std::thread::sleep(MOMENT);
    ensure!(
        starts.quiet(MOMENT),
        "not quiet once the window has passed since the last start ended"
    );

    let began = Instant::now();
    std::thread::sleep(MOMENT);
    starts.happened();
    ensure!(starts.quiet(Duration::ZERO), "an event is not under way");
    ensure!(
        !starts.quiet(began.elapsed()),
        "an event does not start the window"
    );
    Ok(())
}

/// A runtime that notes whether each operation found the agent quiet. A
/// prepare succeeds; everything else fails, which ends a start as well.
#[derive(Default)]
struct Watching(std::sync::Mutex<Vec<bool>>);

impl RuntimeHelper for Watching {
    async fn call(&self, request: HelperRequest) -> HelperResponse {
        if let Ok(mut quiet) = self.0.lock() {
            quiet.push(process_starts!().quiet(Duration::ZERO));
        }
        match (&request.operation, request.environment_id) {
            (AgentOperation::PrepareEnvironment(_), Some(prepared_environment_id)) => {
                HelperResponse::Succeeded {
                    evidence: Box::new(SuccessEvidence::PreparedEnvironment {
                        prepared_environment_id,
                    }),
                }
            }
            _ => HelperResponse::Failed {
                code: FailureCode::Runtime,
                retryable: true,
                diagnostic: None,
            },
        }
    }
}

fn id(n: u32) -> String {
    format!("{n:08x}-0000-4000-8000-000000000001")
}

/// Command `n` of the session, as `tests/dispatch.rs` makes them.
fn command(n: u32, scope: &Value, operation: &Value) -> Result<AgentCommandEnvelope> {
    Ok(serde_json::from_value::<AgentCommandEnvelope>(json!({
        "protocol_version": 1, "command_id": id(100 + n), "operation_id": id(2),
        "idempotency_key": format!("cmd:{n}"), "host_id": id(3), "host_epoch": 1,
        "control_plane_incarnation": id(4), "authority_session_id": id(5), "scope": scope,
        "expected_revision": 1, "issued_at": "2026-10-09T12:00:00.000Z",
        "deadline_at": "2026-10-09T12:01:00.000Z", "request_hash": "", "operation": operation,
    }))?
    .seal_hash()?)
}

/// A runner being prepared, then started (its Start fails), counts from just
/// before the runtime gets the command until its outcome is there. A check the
/// reconciler repeats every pass does not, or no machine would ever be quiet.
#[tokio::test]
async fn preparing_and_starting_a_runner_are_starts_and_a_routine_check_is_not() -> Result<()> {
    let _one = ONE_AT_A_TIME.lock().await;
    let directory = tempfile::Builder::new()
        .prefix("gridops-starts-")
        .tempdir()?;
    let journal = Journal::open(&directory.path().join("journal.sqlite")).await?;
    let runtime = std::sync::Arc::new(Watching::default());
    let dispatcher = Dispatcher::new(journal, std::sync::Arc::clone(&runtime), Trust::default());
    let placement = json!({"kind": "placement", "placement_id": id(6), "backend_id": id(7),
        "generation": 1});
    let resources = json!({"cpu_millis": 1000, "memory_mib": 1024, "disk_bytes": 1_073_741_824});
    let prepare = json!({
        "kind": "prepare_environment", "execution_profile_id": id(8), "profile_revision": 1,
        "workload": "ci_runner",
        "target": {"platform": "github_repository", "installation_id": 1, "repository_id": 10},
        "runtime_kind": "docker", "execution_os": "linux", "architecture": "x64",
        "mode": "ephemeral", "image": "runner:fixture", "labels": [],
        "configuration": {"requires_docker_socket": false}, "resource_request": resources,
        "allocation_ids": [id(9)],
    });

    // Each command, and whether it counts as a start.
    let mut environment = None;
    for (n, what, counts) in [
        (1, "check", false),
        (2, "prepare", true),
        (3, "start", true),
    ] {
        let (scope, operation) = match what {
            "check" => (json!({"kind": "host"}), json!({"kind": "inspect_host"})),
            "prepare" => (placement.clone(), prepare.clone()),
            _ => (
                placement.clone(),
                json!({
                    "kind": "start_runner",
                    "prepared_environment_id": environment.take().context("no environment")?,
                    "execution_profile_id": id(8), "profile_revision": 1,
                    "bootstrap_reference": id(15),
                    "bootstrap_expires_at": "2026-10-09T12:01:00.000Z",
                    "resource_request": resources, "allocation_ids": [id(9)],
                }),
            ),
        };
        let envelope = command(n, &scope, &operation)?;
        ensure!(matches!(envelope.scope, CommandScope::Host) != counts);
        let session = ExpectedAgentSession {
            host_id: envelope.host_id,
            host_epoch: envelope.host_epoch,
            control_plane_incarnation: envelope.control_plane_incarnation,
            authority_session_id: envelope.authority_session_id,
            credential_generation: Generation::new(1)?,
            authority_expires_at: WireTimestamp::from_millis(envelope.issued_at.millis() + 90_000)?,
        };
        let began = Instant::now();
        tokio::time::sleep(MOMENT).await;
        let result = dispatcher
            .dispatch(
                &serde_json::to_vec(&envelope)?,
                &session,
                envelope.issued_at,
            )
            .await?;
        if let CommandOutcome::Succeeded { evidence } = &result.outcome
            && let SuccessEvidence::PreparedEnvironment {
                prepared_environment_id,
            } = evidence.as_ref()
        {
            environment = Some(prepared_environment_id.to_string());
        }
        let since = began.elapsed();
        let seen = std::mem::take(
            &mut *runtime
                .0
                .lock()
                .map_err(|_| anyhow::anyhow!("a call of the runtime panicked"))?,
        );
        ensure!(
            seen == [!counts],
            "{what}: the runtime was called {} time(s); while it ran the agent was quiet: {seen:?}",
            seen.len()
        );
        let starts = process_starts!();
        ensure!(
            starts.quiet(Duration::ZERO),
            "{what}: still under way after its outcome {:?}",
            result.outcome
        );
        ensure!(
            starts.quiet(since) != counts,
            "{what}: whether its end started the window: {}",
            !counts
        );
    }
    Ok(())
}

/// The line that logs "runner picked up job" is a job's start; the other lines
/// of a runner's output are not.
#[tokio::test]
async fn a_job_picked_up_starts_the_window_and_other_output_does_not() -> Result<()> {
    let _one = ONE_AT_A_TIME.lock().await;
    let mut jobs = JobLines::default();
    let began = Instant::now();
    tokio::time::sleep(MOMENT).await;
    jobs.scan(
        "1a2b3c4d",
        b"2026-10-19T15:51:10.0000000Z Job is about to start\n",
    );
    ensure!(
        process_starts!().quiet(began.elapsed()),
        "a line that names no job started the window"
    );
    jobs.scan(
        "1a2b3c4d",
        b"2026-10-19T15:51:11.5828490Z Complete job name: Publish release\n",
    );
    ensure!(
        !process_starts!().quiet(began.elapsed()),
        "a job picked up did not start the window"
    );
    Ok(())
}
