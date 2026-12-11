//! Drives the dispatcher, journal and helper socket together. Commands are
//! real protocol envelopes; the runtime is a recording stand-in, so each test
//! also proves what never reached the privileged side.

use std::sync::{Arc, Mutex};

use anyhow::{Context as _, Result};
use gridops_core::fleet::{
    ids::{DiagnosticId, Generation, PreparedEnvironmentId},
    protocol::{
        agent::{
            AgentCommandEnvelope, AgentOperation, CommandScope, ExpectedAgentSession,
            LocalResourceIdentity,
        },
        outcomes::{
            CommandOutcome, DiagnosticCode, DiagnosticReference, FailureCode, SuccessEvidence,
            UncertainCode,
        },
        primitives::WireTimestamp,
    },
};
use gridops_host_agent::{
    dispatch::{DispatchError, Dispatcher, Registration, Trust},
    helper::{HelperRequest, HelperResponse, RuntimeHelper, StartRemains},
    journal::{Environment, Journal, JournalError},
};
use serde_json::{Value, json};

fn id(n: u32) -> String {
    format!("{n:08x}-0000-4000-8000-000000000001")
}

fn command(n: u32, operation: Value) -> Value {
    let mut value = json!({
        "protocol_version":1,"command_id":id(100 + n),"operation_id":id(2),"idempotency_key":format!("cmd:{n}"),
        "host_id":id(3),"host_epoch":1,"control_plane_incarnation":id(4),"authority_session_id":id(5),
        "scope":{"kind":"placement","placement_id":id(6),"backend_id":id(7),"generation":1},
        "expected_revision":1,"issued_at":"2026-10-09T12:00:00.000Z","deadline_at":"2026-10-09T12:01:00.000Z",
        "request_hash":""
    });
    value["operation"] = operation;
    value
}

fn prepare(workload: &str, docker_socket: bool) -> Value {
    json!({
        "kind":"prepare_environment","execution_profile_id":id(8),"profile_revision":1,"workload":workload,
        "target":{"platform":"github_repository","installation_id":1,"repository_id":10},
        "runtime_kind":"docker","execution_os":"linux","architecture":"x64","mode":"ephemeral",
        "image":"runner:fixture","labels":[],"configuration":{"requires_docker_socket":docker_socket},
        "resource_request":{"cpu_millis":1000,"memory_mib":1024,"disk_bytes":1_073_741_824},
        "allocation_ids":[id(9)]
    })
}

fn start(environment: &str) -> Value {
    json!({"kind":"start_runner","prepared_environment_id":environment,"execution_profile_id":id(8),
        "profile_revision":1,"bootstrap_reference":id(15),"bootstrap_expires_at":"2026-10-09T12:01:00.000Z",
        "resource_request":{"cpu_millis":1000,"memory_mib":1024,"disk_bytes":1_073_741_824},"allocation_ids":[id(9)]})
}

fn exec(container: &str) -> Value {
    json!({"kind":"execute_sandbox","expected_resource":{"kind":"docker","object_id":container},
        "program":"/bin/sh","argv":["-c","true"],"working_directory":null,"timeout_ms":1000,"output_limit_bytes":1024})
}

fn sealed(value: Value) -> Result<Vec<u8>> {
    let envelope = serde_json::from_value::<AgentCommandEnvelope>(value)?.seal_hash()?;
    Ok(serde_json::to_vec(&envelope)?)
}

/// Records every request and plays a runtime that creates `container`.
#[derive(Default)]
struct Recorder {
    requests: Mutex<Vec<HelperRequest>>,
    /// What an interrupted start left; unknown when unset.
    remains: Mutex<Option<StartRemains>>,
    /// Whether each look at an interrupted start was told the host rebooted.
    rebooted: Mutex<Vec<bool>>,
    /// What a start answers instead of starting a runner, when set.
    start_failure: Mutex<Option<HelperResponse>>,
    /// What a cleanup answers instead of removing its runner, when set.
    cleanup_failure: Mutex<Option<HelperResponse>>,
    /// The environment of each `discard_environment`.
    discarded: Mutex<Vec<Option<String>>>,
}

impl Recorder {
    fn calls(&self) -> usize {
        self.requests.lock().map_or(0, |requests| requests.len())
    }
}

impl RuntimeHelper for Recorder {
    async fn discard_environment(&self, request: HelperRequest) {
        if let Ok(mut discarded) = self.discarded.lock() {
            discarded.push(request.environment_id.map(|id| id.to_string()));
        }
    }

    async fn interrupted_start(&self, _request: HelperRequest, rebooted: bool) -> StartRemains {
        if let Ok(mut seen) = self.rebooted.lock() {
            seen.push(rebooted);
        }
        self.remains
            .lock()
            .ok()
            .and_then(|remains| remains.clone())
            .unwrap_or(StartRemains::Unknown)
    }

    async fn call(&self, request: HelperRequest) -> HelperResponse {
        if let Ok(mut requests) = self.requests.lock() {
            requests.push(request.clone());
        }
        if matches!(request.operation, AgentOperation::StartRunner(_)) {
            if let Some(failure) = self
                .start_failure
                .lock()
                .ok()
                .and_then(|failure| failure.clone())
            {
                return failure;
            }
        }
        if let AgentOperation::Cleanup { expected_resource } = &request.operation {
            if let Some(failure) = self
                .cleanup_failure
                .lock()
                .ok()
                .and_then(|failure| failure.clone())
            {
                return failure;
            }
            // Removed. Through the wire form, so it holds whether `Cleaned`
            // requires its identity or not (#331).
            let claim = |at: &str| {
                json!({"resource":expected_resource, at:"2026-10-09T12:00:30.000Z",
                    "evidence":{"id":uuid::Uuid::new_v4(),"code":"runtime"}})
            };
            return HelperResponse::Succeeded {
                evidence: serde_json::from_value(json!({
                    "kind":"cleaned","local_identity":expected_resource,
                    "local_absence":claim("observed_at"),
                    "delayed_start_exclusion":claim("excluded_at"),
                }))
                .unwrap_or_else(|_| unreachable!()),
            };
        }
        let evidence = match (&request.operation, request.environment_id) {
            (AgentOperation::PrepareEnvironment(_), Some(prepared_environment_id)) => {
                SuccessEvidence::PreparedEnvironment {
                    prepared_environment_id,
                }
            }
            (AgentOperation::StartRunner(start), _) => SuccessEvidence::RunnerStarted {
                prepared_environment_id: start.prepared_environment_id,
                execution_profile_id: start.execution_profile_id,
                profile_revision: start.profile_revision,
                local_identity: serde_json::from_value(
                    json!({"kind":"docker","object_id":"owned-container"}),
                )
                .unwrap_or_else(|_| unreachable!()),
            },
            (
                AgentOperation::ExecuteSandbox {
                    expected_resource, ..
                },
                _,
            ) => SuccessEvidence::SandboxExecuted {
                local_identity: expected_resource.clone(),
                exit_status: serde_json::from_value(json!({"kind":"exited","code":0}))
                    .unwrap_or_else(|_| unreachable!()),
                stdout: None,
                stderr: None,
            },
            _ => {
                return HelperResponse::Failed {
                    code: FailureCode::Unsupported,
                    retryable: false,
                    diagnostic: None,
                };
            }
        };
        HelperResponse::Succeeded {
            evidence: Box::new(evidence),
        }
    }
}

struct Harness {
    dispatcher: Dispatcher<Arc<Recorder>>,
    recorder: Arc<Recorder>,
    journal: Journal,
    session: ExpectedAgentSession,
    now: WireTimestamp,
    dir: TempDir,
}

struct TempDir(std::path::PathBuf);
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Harness {
    async fn new(trust: Trust) -> Result<Self> {
        let dir = std::env::temp_dir().join(format!("gridops-host-agent-{}", uuid::Uuid::new_v4()));
        let journal = Journal::open(&dir.join("journal.sqlite")).await?;
        let recorder = Arc::new(Recorder::default());
        let sample = serde_json::from_value::<AgentCommandEnvelope>(command(
            0,
            json!({"kind":"inspect_host"}),
        ))?;
        Ok(Self {
            dispatcher: Dispatcher::new(journal.clone(), Arc::clone(&recorder), trust),
            recorder,
            journal,
            session: ExpectedAgentSession {
                host_id: sample.host_id,
                host_epoch: sample.host_epoch,
                control_plane_incarnation: sample.control_plane_incarnation,
                authority_session_id: sample.authority_session_id,
                credential_generation: Generation::new(1)?,
                authority_expires_at: WireTimestamp::from_millis(
                    sample.issued_at.millis() + 90_000,
                )?,
            },
            now: sample.issued_at,
            dir: TempDir(dir),
        })
    }

    /// Sends a command the agent had received before it stopped part way.
    async fn interrupted(&self, n: u32, operation: Value) -> Result<CommandOutcome> {
        let body = sealed(command(n, operation))?;
        self.journal
            .receive(&serde_json::from_slice(&body)?)
            .await?;
        Ok(self.send(&body).await?)
    }

    async fn send(&self, body: &[u8]) -> Result<CommandOutcome, DispatchError> {
        Ok(self
            .dispatcher
            .dispatch(body, &self.session, self.now)
            .await?
            .outcome)
    }

    /// Prepares and starts one environment, returning its ID.
    async fn started(&self, workload: &str) -> Result<String> {
        let CommandOutcome::Succeeded { evidence } = self
            .send(&sealed(command(1, prepare(workload, false)))?)
            .await?
        else {
            anyhow::bail!("prepare failed");
        };
        let SuccessEvidence::PreparedEnvironment {
            prepared_environment_id,
        } = *evidence
        else {
            anyhow::bail!("unexpected prepare evidence");
        };
        let environment = prepared_environment_id.to_string();
        let outcome = self.send(&sealed(command(2, start(&environment)))?).await?;
        assert!(
            matches!(outcome, CommandOutcome::Succeeded { .. }),
            "{outcome:?}"
        );
        Ok(environment)
    }
}

impl Harness {
    /// Prepares one environment and starts nothing, returning its ID.
    async fn prepared(&self) -> Result<String> {
        let CommandOutcome::Succeeded { evidence } = self
            .send(&sealed(command(1, prepare("ci_runner", false)))?)
            .await?
        else {
            anyhow::bail!("prepare failed");
        };
        let SuccessEvidence::PreparedEnvironment {
            prepared_environment_id,
        } = *evidence
        else {
            anyhow::bail!("unexpected prepare evidence");
        };
        Ok(prepared_environment_id.to_string())
    }

    /// The runner the journal binds to the fixture's placement.
    async fn bound(&self) -> Result<Option<LocalResourceIdentity>> {
        Ok(self
            .journal
            .placement_environment(id(6).parse()?, Generation::new(1)?)
            .await?
            .and_then(|environment| environment.local_identity))
    }

    /// The runners the helper was asked to clean up, by object ID.
    fn cleanups(&self) -> Result<Vec<String>> {
        let requests = self
            .recorder
            .requests
            .lock()
            .map_err(|_| anyhow::anyhow!("poisoned"))?;
        requests
            .iter()
            .filter_map(|request| match &request.operation {
                AgentOperation::Cleanup { expected_resource } => Some(expected_resource),
                _ => None,
            })
            .map(|resource| {
                serde_json::to_value(resource)?["object_id"]
                    .as_str()
                    .map(str::to_owned)
                    .context("a Docker object")
            })
            .collect()
    }

    /// Each lookup of a runner by its environment, as whether it was told
    /// the host rebooted since the start was received.
    fn discarded(&self) -> Result<Vec<Option<String>>> {
        Ok(self
            .recorder
            .discarded
            .lock()
            .map_err(|_| anyhow::anyhow!("poisoned"))?
            .clone())
    }

    fn lookups(&self) -> Result<Vec<bool>> {
        Ok(self
            .recorder
            .rebooted
            .lock()
            .map_err(|_| anyhow::anyhow!("poisoned"))?
            .clone())
    }

    /// Records the received command `body` as received in an earlier boot.
    async fn received_before_a_reboot(&self, body: &[u8]) -> Result<()> {
        let journal = sqlx::SqlitePool::connect(&format!(
            "sqlite://{}",
            self.dir.0.join("journal.sqlite").display()
        ))
        .await?;
        sqlx::query("UPDATE commands SET boot_id='an-earlier-boot' WHERE command_id=?")
            .bind(id_of(body)?)
            .execute(&journal)
            .await?;
        journal.close().await;
        Ok(())
    }
}

fn refused(outcome: &CommandOutcome, expected: FailureCode) -> bool {
    matches!(outcome, CommandOutcome::Failed { code, retryable: false, .. } if *code == expected)
}

#[tokio::test]
async fn sandbox_commands_reach_only_the_owned_fix_container() -> Result<()> {
    let h = Harness::new(Trust::default()).await?;
    h.started("fix_sandbox").await?;
    let outcome = h
        .send(&sealed(command(3, exec("owned-container")))?)
        .await?;
    assert!(
        matches!(outcome, CommandOutcome::Succeeded { .. }),
        "{outcome:?}"
    );
    let calls = h.recorder.calls();

    // Another container, a container from another placement generation, and
    // a CI runner's container are all refused before the helper sees them.
    assert!(refused(
        &h.send(&sealed(command(4, exec("someone-elses-container")))?)
            .await?,
        FailureCode::Permission
    ));
    let mut other_generation = command(5, exec("owned-container"));
    other_generation["scope"]["generation"] = 2.into();
    assert!(refused(
        &h.send(&sealed(other_generation)?).await?,
        FailureCode::Permission
    ));
    assert_eq!(h.recorder.calls(), calls);

    let ci = Harness::new(Trust::default()).await?;
    ci.started("ci_runner").await?;
    let calls = ci.recorder.calls();
    assert!(refused(
        &ci.send(&sealed(command(3, exec("owned-container")))?)
            .await?,
        FailureCode::Permission
    ));
    assert_eq!(ci.recorder.calls(), calls);
    Ok(())
}

#[tokio::test]
async fn arbitrary_and_cross_host_commands_never_reach_the_helper() -> Result<()> {
    let h = Harness::new(Trust::default()).await?;
    for kind in ["host_shell", "powershell", "desktop_click", "exec"] {
        let mut value = command(1, exec("owned-container"));
        value["operation"]["kind"] = kind.into();
        let body = serde_json::to_vec(&value)?;
        assert!(
            matches!(h.send(&body).await, Err(DispatchError::Contract(_))),
            "{kind}"
        );
    }
    for (field, value) in [
        ("host_id", json!(id(99))),
        ("host_epoch", json!(2)),
        ("authority_session_id", json!(id(98))),
    ] {
        let mut other = command(2, json!({"kind":"inspect_host"}));
        other["scope"] = json!({"kind":"host"});
        other[field] = value;
        assert!(
            matches!(
                h.send(&sealed(other)?).await,
                Err(DispatchError::Command(_))
            ),
            "{field}"
        );
    }
    // Lifecycle commands for resources this agent never created are refused.
    let stop = json!({"kind":"stop","expected_resource":{"kind":"docker","object_id":"owned-container"},"mode":"cancel_busy"});
    assert!(refused(
        &h.send(&sealed(command(3, stop))?).await?,
        FailureCode::Permission
    ));
    assert_eq!(h.recorder.calls(), 0);
    Ok(())
}

#[tokio::test]
async fn docker_socket_sharing_requires_declared_trust() -> Result<()> {
    let untrusted = Harness::new(Trust::default()).await?;
    let body = sealed(command(1, prepare("ci_runner", true)))?;
    assert!(refused(
        &untrusted.send(&body).await?,
        FailureCode::Permission
    ));
    assert_eq!(untrusted.recorder.calls(), 0);

    let trusted = Harness::new(Trust {
        docker_socket: true,
    })
    .await?;
    assert!(matches!(
        trusted.send(&body).await?,
        CommandOutcome::Succeeded { .. }
    ));
    let requests = trusted
        .recorder
        .requests
        .lock()
        .map_err(|_| anyhow::anyhow!("poisoned"))?;
    assert!(requests[0].docker_socket);
    Ok(())
}

#[tokio::test]
async fn redelivery_replays_the_journal_and_interrupted_work_is_uncertain() -> Result<()> {
    let h = Harness::new(Trust::default()).await?;
    let body = sealed(command(1, prepare("ci_runner", false)))?;
    let first = h.dispatcher.dispatch(&body, &h.session, h.now).await?;
    let again = h.dispatcher.dispatch(&body, &h.session, h.now).await?;
    assert_eq!(first, again);
    assert_eq!(h.recorder.calls(), 1);

    // Same command ID, different request: a conflict, never a second run.
    let mut changed = command(1, prepare("ci_runner", false));
    changed["idempotency_key"] = "cmd:changed".into();
    assert!(matches!(
        h.send(&sealed(changed)?).await,
        Err(DispatchError::Journal(JournalError::Conflict))
    ));

    // A receipt with no result means the agent stopped mid-operation.
    let interrupted = sealed(command(2, json!({"kind":"inspect_host"})).tap_host())?;
    h.journal
        .receive(&serde_json::from_slice(&interrupted)?)
        .await?;
    let outcome = h.send(&interrupted).await?;
    assert_eq!(
        outcome,
        CommandOutcome::Uncertain {
            code: UncertainCode::LocalStateUnknown,
            diagnostic: None
        }
    );
    assert_eq!(h.recorder.calls(), 1);
    Ok(())
}

/// The 2026-10-21 lockout came from a reboot during a prepare that had
/// journaled nothing, reported as unknown. What the journal and the runtime
/// show is reported instead; only what they can't tell stays uncertain.
#[tokio::test]
async fn interrupted_prepares_and_starts_report_what_they_left() -> Result<()> {
    let h = Harness::new(Trust::default()).await?;
    let cut_short = |outcome: &CommandOutcome| {
        matches!(
            outcome,
            CommandOutcome::Failed {
                code: FailureCode::Cancelled,
                ..
            }
        )
    };

    // No environment journaled: nothing of the prepare can be reached.
    assert!(cut_short(
        &h.interrupted(1, prepare("ci_runner", false)).await?
    ));

    // The environment was journaled, so the prepare finished.
    let envelope: AgentCommandEnvelope =
        serde_json::from_value(command(2, prepare("ci_runner", false)))?;
    let (
        AgentOperation::PrepareEnvironment(prepared),
        CommandScope::Placement {
            placement_id,
            generation,
            ..
        },
    ) = (&envelope.operation, &envelope.scope)
    else {
        anyhow::bail!("not a placement prepare");
    };
    let id = PreparedEnvironmentId::try_new(uuid::Uuid::new_v4())?;
    h.journal
        .record_environment(&Environment {
            id,
            placement_id: *placement_id,
            generation: *generation,
            workload: prepared.workload,
            runtime_kind: prepared.runtime_kind,
            execution_os: prepared.execution_os,
            docker_socket: false,
            prepare: prepared.clone(),
            local_identity: None,
        })
        .await?;
    let CommandOutcome::Succeeded { evidence } =
        h.interrupted(2, prepare("ci_runner", false)).await?
    else {
        anyhow::bail!("a journaled prepare reads as not done");
    };
    assert_eq!(
        *evidence,
        SuccessEvidence::PreparedEnvironment {
            prepared_environment_id: id
        }
    );

    // A start the runtime finds nothing of, received before the host's last
    // boot, never launched a runner.
    let body = sealed(command(3, start(&id.to_string())))?;
    h.journal.receive(&serde_json::from_slice(&body)?).await?;
    let journal = sqlx::SqlitePool::connect(&format!(
        "sqlite://{}",
        h.dir.0.join("journal.sqlite").display()
    ))
    .await?;
    sqlx::query("UPDATE commands SET boot_id='an-earlier-boot' WHERE command_id=?")
        .bind(id_of(&body)?)
        .execute(&journal)
        .await?;
    *h.recorder
        .remains
        .lock()
        .map_err(|_| anyhow::anyhow!("poisoned"))? = Some(StartRemains::Nothing);
    assert!(cut_short(&h.send(&body).await?));

    // A runner it finds is the one the start launched, and is now owned.
    let runner: LocalResourceIdentity =
        serde_json::from_value(json!({"kind":"docker","object_id":"launched-container"}))?;
    *h.recorder
        .remains
        .lock()
        .map_err(|_| anyhow::anyhow!("poisoned"))? = Some(StartRemains::Runner(runner.clone()));
    let CommandOutcome::Succeeded { evidence } = h.interrupted(4, start(&id.to_string())).await?
    else {
        anyhow::bail!("a launched runner reads as not started");
    };
    assert!(matches!(
        evidence.as_ref(),
        SuccessEvidence::RunnerStarted { local_identity, .. } if *local_identity == runner
    ));
    let owned = h
        .journal
        .placement_environment(*placement_id, *generation)
        .await?
        .context("environment")?;
    assert_eq!(owned.local_identity, Some(runner));
    assert_eq!(
        *h.recorder
            .rebooted
            .lock()
            .map_err(|_| anyhow::anyhow!("poisoned"))?,
        [true, false]
    );
    assert_eq!(h.recorder.calls(), 0);
    Ok(())
}

fn id_of(body: &[u8]) -> Result<String> {
    Ok(serde_json::from_slice::<AgentCommandEnvelope>(body)?
        .command_id
        .to_string())
}

trait HostScope {
    fn tap_host(self) -> Self;
}
impl HostScope for Value {
    fn tap_host(mut self) -> Self {
        self["scope"] = json!({"kind":"host"});
        self
    }
}

#[cfg(unix)]
#[tokio::test]
async fn helper_socket_refuses_requests_outside_the_protocol() -> Result<()> {
    use gridops_host_agent::helper::{SocketHelper, serve};
    use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};

    let dir = std::env::temp_dir().join(format!("gha-{}", &uuid::Uuid::new_v4().to_string()[..8]));
    std::fs::create_dir_all(&dir)?;
    let _cleanup = TempDir(dir.clone());
    let path = dir.join("helper.sock");
    let recorder = Arc::new(Recorder::default());
    tokio::spawn(serve(
        tokio::net::UnixListener::bind(&path)?,
        Arc::clone(&recorder),
    ));

    for raw in [
        json!({"kind":"host_shell","command":"rm -rf /"}),
        json!({"environment_id":null,"docker_socket":false,"operation":{"kind":"shell","command":"id"}}),
        json!({"environment_id":null,"docker_socket":false,"operation":{"kind":"inspect_host"},"extra":true}),
    ] {
        let mut stream = tokio::net::UnixStream::connect(&path).await?;
        stream.write_all(format!("{raw}\n").as_bytes()).await?;
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).await?;
        let response: HelperResponse = serde_json::from_str(&line)?;
        assert_eq!(
            response,
            HelperResponse::Failed {
                code: FailureCode::Configuration,
                retryable: false,
                diagnostic: None,
            }
        );
    }
    assert_eq!(recorder.calls(), 0);

    let response = SocketHelper::new(path)
        .call(serde_json::from_value(json!({"environment_id":null,"docker_socket":false,"operation":{"kind":"inspect_host"}}))?)
        .await;
    assert_eq!(
        response,
        HelperResponse::Failed {
            code: FailureCode::Unsupported,
            retryable: false,
            diagnostic: None,
        }
    );
    assert_eq!(recorder.calls(), 1);
    Ok(())
}

/// B-3: a helper failure may carry a diagnostic. The field is optional and
/// left out when absent, so every failure without one keeps its wire form
/// byte for byte, and the helper still refuses anything else.
#[test]
fn helper_failures_keep_their_wire_form_and_may_carry_a_diagnostic() -> Result<()> {
    let plain = HelperResponse::Failed {
        code: FailureCode::Runtime,
        retryable: true,
        diagnostic: None,
    };
    let wire = r#"{"kind":"failed","code":"runtime","retryable":true}"#;
    assert_eq!(serde_json::to_string(&plain)?, wire);
    assert_eq!(serde_json::from_str::<HelperResponse>(wire)?, plain);

    let refused = HelperResponse::Failed {
        code: FailureCode::Configuration,
        retryable: false,
        diagnostic: Some(DiagnosticReference {
            id: DiagnosticId::try_new(uuid::Uuid::new_v4())?,
            code: DiagnosticCode::RegistrationRefused,
        }),
    };
    let line = serde_json::to_string(&refused)?;
    assert!(line.contains(r#""code":"registration_refused""#), "{line}");
    assert_eq!(serde_json::from_str::<HelperResponse>(&line)?, refused);

    assert!(
        serde_json::from_str::<HelperResponse>(
            r#"{"kind":"failed","code":"runtime","retryable":true,"extra":1}"#
        )
        .is_err()
    );
    Ok(())
}

/// B-3: the diagnostic a helper reports reaches the command's outcome, which
/// is what the reconciler (#139) branches on.
#[tokio::test]
async fn a_helper_diagnostic_reaches_the_command_outcome() -> Result<()> {
    let h = Harness::new(Trust::default()).await?;
    let CommandOutcome::Succeeded { evidence } = h
        .send(&sealed(command(1, prepare("ci_runner", false)))?)
        .await?
    else {
        anyhow::bail!("prepare failed");
    };
    let SuccessEvidence::PreparedEnvironment {
        prepared_environment_id,
    } = *evidence
    else {
        anyhow::bail!("unexpected prepare evidence");
    };
    let diagnostic = DiagnosticReference {
        id: DiagnosticId::try_new(uuid::Uuid::new_v4())?,
        code: DiagnosticCode::RegistrationRefused,
    };
    *h.recorder
        .start_failure
        .lock()
        .map_err(|_| anyhow::anyhow!("poisoned"))? = Some(HelperResponse::Failed {
        code: FailureCode::Configuration,
        retryable: false,
        diagnostic: Some(diagnostic.clone()),
    });
    let outcome = h
        .send(&sealed(command(
            2,
            start(&prepared_environment_id.to_string()),
        ))?)
        .await?;
    assert_eq!(
        outcome,
        CommandOutcome::Failed {
            code: FailureCode::Configuration,
            retryable: false,
            diagnostic: Some(diagnostic),
        }
    );
    Ok(())
}

/// #339: during a `/bootstrap` outage only the runtime's refusal of the
/// missing material (`configuration`) becomes the control plane's failure. A
/// machine-side failure, such as an unreachable helper socket, keeps its own
/// code, so the machine's start gate still sees it.
#[tokio::test]
async fn an_unavailable_fetch_excuses_only_the_missing_material_refusal() -> Result<()> {
    for (runtime, expected) in [
        (
            FailureCode::Configuration,
            (FailureCode::ControlPlane, true),
        ),
        (FailureCode::Dependency, (FailureCode::Dependency, true)),
        (FailureCode::Runtime, (FailureCode::Runtime, false)),
    ] {
        let h = Harness::new(Trust::default()).await?;
        let CommandOutcome::Succeeded { evidence } = h
            .send(&sealed(command(1, prepare("ci_runner", false)))?)
            .await?
        else {
            anyhow::bail!("prepare failed");
        };
        let SuccessEvidence::PreparedEnvironment {
            prepared_environment_id,
        } = *evidence
        else {
            anyhow::bail!("unexpected prepare evidence");
        };
        let retryable = runtime == FailureCode::Dependency;
        *h.recorder
            .start_failure
            .lock()
            .map_err(|_| anyhow::anyhow!("poisoned"))? = Some(HelperResponse::Failed {
            code: runtime,
            retryable,
            diagnostic: None,
        });
        let outcome = h
            .dispatcher
            .dispatch_with(
                &sealed(command(2, start(&prepared_environment_id.to_string())))?,
                &h.session,
                h.now,
                Registration::Unavailable,
            )
            .await?
            .outcome;
        assert_eq!(
            outcome,
            CommandOutcome::Failed {
                code: expected.0,
                retryable: expected.1,
                diagnostic: None,
            },
            "the runtime answered {runtime:?} during a /bootstrap outage"
        );
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// #331: a cleanup addressed by placement. The server never learned the
// runtime object of a start that was never confirmed, so it asks the agent to
// clean whatever its journal binds to the placement.
// ---------------------------------------------------------------------------

fn cleanup_by_placement() -> Value {
    json!({"kind":"cleanup_placement"})
}

fn docker(object_id: &str) -> Result<LocalResourceIdentity> {
    Ok(serde_json::from_value(
        json!({"kind":"docker","object_id":object_id}),
    )?)
}

/// The object ID the agent answered cleaned, or `None` when it named none.
/// `Cleaned` and both its claims must name the same object, or none.
fn cleaned_object(outcome: &CommandOutcome) -> Result<Option<String>> {
    let CommandOutcome::Succeeded { evidence } = outcome else {
        anyhow::bail!("not cleaned: {outcome:?}");
    };
    let evidence = serde_json::to_value(evidence)?;
    anyhow::ensure!(evidence["kind"] == "cleaned", "not cleaned: {evidence}");
    let named = [
        &evidence["local_identity"],
        &evidence["local_absence"]["resource"],
        &evidence["delayed_start_exclusion"]["resource"],
    ]
    .map(|resource| resource["object_id"].as_str().map(str::to_owned));
    anyhow::ensure!(
        named.iter().all(|object| *object == named[0]),
        "the claims name different objects: {evidence}"
    );
    Ok(named[0].clone())
}

/// Brief AC1, design 2 (#331): a cleanup by placement cleans what the
/// agent's journal binds to the placement. A runner its start bound is
/// cleaned exactly as a cleanup naming it would be, with no lookup. With no
/// runner bound (the start was never confirmed), the agent looks the runner
/// up by its environment, binds what it finds and cleans that. No start was
/// received, so the lookup is not told of a reboot since one.
#[tokio::test]
async fn a_cleanup_by_placement_cleans_the_runner_bound_to_the_placement_or_the_one_found()
-> Result<()> {
    let h = Harness::new(Trust::default()).await?;
    h.started("ci_runner").await?;
    let outcome = h.send(&sealed(command(3, cleanup_by_placement()))?).await?;
    assert_eq!(
        cleaned_object(&outcome)?.as_deref(),
        Some("owned-container")
    );
    assert_eq!(h.cleanups()?, ["owned-container"]);
    assert!(h.lookups()?.is_empty(), "a bound runner needs no lookup");

    let h = Harness::new(Trust::default()).await?;
    h.prepared().await?;
    *h.recorder
        .remains
        .lock()
        .map_err(|_| anyhow::anyhow!("poisoned"))? =
        Some(StartRemains::Runner(docker("found-container")?));
    let outcome = h.send(&sealed(command(3, cleanup_by_placement()))?).await?;
    assert_eq!(
        cleaned_object(&outcome)?.as_deref(),
        Some("found-container")
    );
    assert_eq!(h.cleanups()?, ["found-container"]);
    assert_eq!(
        h.bound().await?,
        Some(docker("found-container")?),
        "the runner found is bound to the placement"
    );
    assert_eq!(h.lookups()?, [false]);
    Ok(())
}

/// Brief AC2 and AC3 (#331): nothing of the placement exists, so the cleanup
/// by placement answers `Cleaned` naming no runtime object, and the runtime
/// is never asked to remove a runner. What the environment left on the host
/// is discarded: the answer settles the placement, and nothing reaches the
/// environment again (#333 review). Either the lookup by environment finds
/// no runner (the start never made one, or it is gone already), or no
/// environment was journaled for the placement: a prepare journals its
/// environment before anything runs, so nothing of it ever ran, and the
/// runtime is not even asked.
#[tokio::test]
async fn a_cleanup_by_placement_answers_absence_when_nothing_of_the_placement_exists() -> Result<()>
{
    let h = Harness::new(Trust::default()).await?;
    let environment = h.prepared().await?;
    *h.recorder
        .remains
        .lock()
        .map_err(|_| anyhow::anyhow!("poisoned"))? = Some(StartRemains::Nothing);
    let outcome = h.send(&sealed(command(3, cleanup_by_placement()))?).await?;
    assert_eq!(cleaned_object(&outcome)?, None);
    assert!(h.cleanups()?.is_empty());
    assert_eq!(h.lookups()?, [false]);
    assert_eq!(h.bound().await?, None);
    assert_eq!(h.discarded()?, [Some(environment)]);

    let h = Harness::new(Trust::default()).await?;
    let outcome = h.send(&sealed(command(3, cleanup_by_placement()))?).await?;
    assert_eq!(cleaned_object(&outcome)?, None);
    assert_eq!(h.recorder.calls(), 0);
    assert!(h.lookups()?.is_empty());
    assert!(h.discarded()?.is_empty());
    Ok(())
}

/// Brief AC4, design 2 (#331): the lookup runs again each time. The recovery
/// of an interrupted start journaled `unknown` (the runtime could not tell
/// then), and that answer sticks to the start. The cleanup by placement does
/// not trust it: it asks the runtime again, told the host rebooted since the
/// start was received, and uses what the runtime answers now.
#[tokio::test]
async fn a_cleanup_by_placement_looks_again_rather_than_trust_an_earlier_unknown() -> Result<()> {
    let h = Harness::new(Trust::default()).await?;
    let environment = h.prepared().await?;
    let body = sealed(command(2, start(&environment)))?;
    h.journal.receive(&serde_json::from_slice(&body)?).await?;
    h.received_before_a_reboot(&body).await?;
    assert_eq!(
        h.send(&body).await?,
        CommandOutcome::Uncertain {
            code: UncertainCode::LocalStateUnknown,
            diagnostic: None
        },
        "the recovery could not tell what the start left"
    );

    // The runtime answers now.
    *h.recorder
        .remains
        .lock()
        .map_err(|_| anyhow::anyhow!("poisoned"))? =
        Some(StartRemains::Runner(docker("launched-container")?));
    let outcome = h.send(&sealed(command(3, cleanup_by_placement()))?).await?;
    assert_eq!(
        cleaned_object(&outcome)?.as_deref(),
        Some("launched-container")
    );
    assert_eq!(h.cleanups()?, ["launched-container"]);
    assert_eq!(h.bound().await?, Some(docker("launched-container")?));
    assert_eq!(h.lookups()?, [true, true]);
    Ok(())
}

/// Brief AC5, design 3 (#331): `Cleaned` only once the runner is gone or is
/// proven never to have existed. A lookup that can't tell answers unknown,
/// binds nothing and removes nothing. A runtime that fails the removal
/// answers its failure.
#[tokio::test]
async fn a_cleanup_by_placement_claims_nothing_it_cannot_prove() -> Result<()> {
    let h = Harness::new(Trust::default()).await?;
    h.prepared().await?;
    let outcome = h.send(&sealed(command(3, cleanup_by_placement()))?).await?;
    assert_eq!(
        outcome,
        CommandOutcome::Uncertain {
            code: UncertainCode::LocalStateUnknown,
            diagnostic: None
        }
    );
    assert!(h.cleanups()?.is_empty());
    assert_eq!(h.bound().await?, None);
    assert_eq!(h.lookups()?, [false]);

    let h = Harness::new(Trust::default()).await?;
    h.started("ci_runner").await?;
    *h.recorder
        .cleanup_failure
        .lock()
        .map_err(|_| anyhow::anyhow!("poisoned"))? = Some(HelperResponse::Failed {
        code: FailureCode::Runtime,
        retryable: true,
        diagnostic: None,
    });
    let outcome = h.send(&sealed(command(3, cleanup_by_placement()))?).await?;
    assert_eq!(
        outcome,
        CommandOutcome::Failed {
            code: FailureCode::Runtime,
            retryable: true,
            diagnostic: None,
        }
    );
    assert_eq!(h.cleanups()?, ["owned-container"]);
    Ok(())
}

/// Answers every `docker` call as Docker would in the state named by the
/// `state` file beside it, and appends the call's arguments to `calls`.
#[cfg(unix)]
const LOOKUP_STAND_IN: &str = r#"#!/bin/sh
echo "$@" >> "$(dirname "$0")/calls"
case "$(cat "$(dirname "$0")/state")" in
  gone) echo 'Error: No such object: runner' >&2; exit 1 ;;
  *) echo 'Cannot connect to the Docker daemon. Is the docker daemon running?' >&2; exit 1 ;;
esac
"#;

/// Design 6 and handoff-A finding 4 (#331), on the Docker runtime: a cleanup
/// by placement looks the runner up by its environment's name,
/// `gridops-<environment>`. With no such container it answers `Cleaned`
/// naming none. While Docker can't be reached it answers unknown, and soon:
/// the agent runs one command at a time, so a cleanup that waited out
/// Docker's start after a reboot (a minute) would hold every other command
/// behind it, past its own 55 s deadline.
#[cfg(unix)]
#[tokio::test]
async fn a_docker_cleanup_by_placement_finds_the_runner_by_its_environment_and_answers_soon()
-> Result<()> {
    use std::os::unix::fs::PermissionsExt as _;

    let name = "a_docker_cleanup_by_placement_finds_the_runner_by_its_environment_and_answers_soon";
    let Some(stand_in) = std::env::var_os("STAND_IN_DOCKER") else {
        // The runtime runs `docker` from PATH, which a test can't change for
        // its own process, so it reruns itself with the stand-in first.
        let directory =
            std::env::temp_dir().join(format!("gridops-docker-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&directory)?;
        let _cleanup = TempDir(directory.clone());
        let script = directory.join("docker");
        std::fs::write(&script, LOOKUP_STAND_IN)?;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))?;
        let status = std::process::Command::new(std::env::current_exe()?)
            .args(["--exact", name])
            .env(
                "PATH",
                format!("{}:{}", directory.display(), std::env::var("PATH")?),
            )
            .env("STAND_IN_DOCKER", &directory)
            .status()?;
        anyhow::ensure!(status.success(), "the run with the stand-in Docker failed");
        return Ok(());
    };
    let stand_in = std::path::PathBuf::from(stand_in);
    let h = Harness::new(Trust::default()).await?;
    let envelope: AgentCommandEnvelope =
        serde_json::from_value(command(1, prepare("ci_runner", false)))?;
    let (
        AgentOperation::PrepareEnvironment(prepared),
        CommandScope::Placement {
            placement_id,
            generation,
            ..
        },
    ) = (&envelope.operation, &envelope.scope)
    else {
        anyhow::bail!("not a placement prepare");
    };
    let environment = PreparedEnvironmentId::try_new(uuid::Uuid::new_v4())?;
    h.journal
        .record_environment(&Environment {
            id: environment,
            placement_id: *placement_id,
            generation: *generation,
            workload: prepared.workload,
            runtime_kind: prepared.runtime_kind,
            execution_os: prepared.execution_os,
            docker_socket: false,
            prepare: prepared.clone(),
            local_identity: None,
        })
        .await?;
    let dispatcher = Dispatcher::new(
        h.journal.clone(),
        gridops_host_agent::docker::DockerRuntime::new(None, None),
        Trust::default(),
    );

    for (n, state) in [(2, "gone"), (3, "unreachable")] {
        std::fs::write(stand_in.join("state"), state)?;
        let _ = std::fs::remove_file(stand_in.join("calls"));
        let started = std::time::Instant::now();
        let outcome = dispatcher
            .dispatch(
                &sealed(command(n, cleanup_by_placement()))?,
                &h.session,
                h.now,
            )
            .await?
            .outcome;
        let waited = started.elapsed();
        match state {
            "gone" => assert_eq!(cleaned_object(&outcome)?, None, "{state}"),
            _ => assert_eq!(
                outcome,
                CommandOutcome::Uncertain {
                    code: UncertainCode::LocalStateUnknown,
                    diagnostic: None
                },
                "{state}"
            ),
        }
        assert!(
            waited < std::time::Duration::from_secs(30),
            "{state}: answered after {waited:?}"
        );
        let calls = std::fs::read_to_string(stand_in.join("calls")).unwrap_or_default();
        assert!(
            calls.contains(&format!("gridops-{environment}")),
            "{state}: Docker was asked about {calls:?}"
        );
    }
    Ok(())
}
