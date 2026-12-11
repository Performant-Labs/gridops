//! The privileged runtime helper boundary.
//!
//! The network-facing agent runs unprivileged and never touches a runtime
//! directly. It sends the helper one typed, already-authorized operation per
//! request over a local socket. The request type is a closed set of fleet
//! operations, so there is no way to express a host shell, a desktop action or
//! another host's resource, and anything that doesn't parse is refused before
//! the helper sees it.

use std::{
    future::Future,
    pin::Pin,
    process::Stdio,
    task::{Context, Poll},
};

use gridops_core::fleet::{
    ids::PreparedEnvironmentId,
    protocol::{
        agent::{AgentOperation, LocalResourceIdentity, PrepareEnvironment},
        inventory::ObservedBackend,
        outcomes::{DiagnosticReference, FailureCode, SuccessEvidence},
    },
};
use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncRead, ReadBuf},
    process::{Child, ChildStdout, Command},
};

/// Requests and responses on the socket are bounded like agent JSON.
pub const MAX_MESSAGE_BYTES: usize = gridops_core::fleet::protocol::primitives::MAX_JSON_BYTES;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HelperRequest {
    /// The journaled environment the operation runs in, when it has one.
    pub environment_id: Option<PreparedEnvironmentId>,
    /// Whether the operator declared Docker socket sharing as trusted on this
    /// host. The helper mounts the socket only when this and the profile agree.
    pub docker_socket: bool,
    /// What the environment was prepared with, from the journal. Start and
    /// later operations need it; the start command itself doesn't repeat it.
    #[serde(default)]
    pub prepared: Option<PrepareEnvironment>,
    /// One-time registration material for a start, fetched by the agent.
    #[serde(default)]
    pub bootstrap: Option<Bootstrap>,
    pub operation: AgentOperation,
}

/// Runner registration material. Never printed.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Bootstrap(pub String);

impl std::fmt::Debug for Bootstrap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Bootstrap([redacted])")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum HelperResponse {
    Succeeded {
        evidence: Box<SuccessEvidence>,
    },
    Failed {
        code: FailureCode,
        retryable: bool,
        /// Why, when the runtime can tell (a GitLab runner's refused token or
        /// idle expiry). Absent from the wire when `None`, so every other
        /// failure keeps its form.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        diagnostic: Option<DiagnosticReference>,
    },
}

/// What a start cut short by an agent restart left in its environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartRemains {
    /// The runner the start launched, whether or not it still runs.
    Runner(LocalResourceIdentity),
    /// Nothing: no runner from this start exists.
    Nothing,
    /// The runtime can't tell.
    Unknown,
}

pub trait RuntimeHelper: Send + Sync {
    fn call(&self, request: HelperRequest) -> impl Future<Output = HelperResponse> + Send;

    /// What a start in the request's environment launched before the agent
    /// stopped part way through it. `rebooted` says the host has booted since
    /// the agent received the start, so no process it spawned still runs.
    ///
    /// A cleanup by placement asks it too, for an environment with no runner
    /// bound, and asks again each time rather than trust an earlier answer
    /// (#331); the request's operation is then `CleanupPlacement`, and a
    /// runtime may answer it sooner. Through the `SocketHelper` it is unknown.
    fn interrupted_start(
        &self,
        _request: HelperRequest,
        _rebooted: bool,
    ) -> impl Future<Output = StartRemains> + Send {
        async { StartRemains::Unknown }
    }

    /// Removes what the request's environment left on the host when no
    /// runner of it exists: a cleanup by placement that finds nothing (#331)
    /// settles the placement, and no later command reaches the environment.
    /// The native runtime removes the environment's directory (its runner
    /// copy and configuration). Docker keeps nothing on disk for an
    /// environment until its container exists, and finds a runner's shared
    /// folders from the container's mounts, so it has nothing to remove.
    fn discard_environment(&self, _request: HelperRequest) -> impl Future<Output = ()> + Send {
        async {}
    }

    /// Execution backends this host can offer right now, for inventory.
    fn backends(&self) -> impl Future<Output = Vec<ObservedBackend>> + Send {
        async { Vec::new() }
    }

    /// A started runner's console output from its beginning, ending when the
    /// runner stops. Reading it again yields the same bytes, so an upload can
    /// resume where `GridOps` left off. `None` when the runner is gone or this
    /// runtime can't stream its output.
    fn output(
        &self,
        _resource: LocalResourceIdentity,
    ) -> impl Future<Output = Option<RunnerOutput>> + Send {
        async { None }
    }
}

/// A runner's console output.
pub type RunnerOutput = Pin<Box<dyn AsyncRead + Send>>;

/// A child process's stdout. Dropping it stops the process.
pub struct ChildOutput {
    _child: Child,
    stdout: ChildStdout,
}

impl ChildOutput {
    pub fn spawn(command: &mut Command) -> Option<RunnerOutput> {
        let mut child = command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .ok()?;
        let stdout = child.stdout.take()?;
        Some(Box::pin(Self {
            _child: child,
            stdout,
        }))
    }
}

impl AsyncRead for ChildOutput {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.get_mut().stdout).poll_read(cx, buf)
    }
}

impl<H: RuntimeHelper> RuntimeHelper for std::sync::Arc<H> {
    fn call(&self, request: HelperRequest) -> impl Future<Output = HelperResponse> + Send {
        (**self).call(request)
    }

    fn output(
        &self,
        resource: LocalResourceIdentity,
    ) -> impl Future<Output = Option<RunnerOutput>> + Send {
        (**self).output(resource)
    }

    fn backends(&self) -> impl Future<Output = Vec<ObservedBackend>> + Send {
        (**self).backends()
    }

    fn interrupted_start(
        &self,
        request: HelperRequest,
        rebooted: bool,
    ) -> impl Future<Output = StartRemains> + Send {
        (**self).interrupted_start(request, rebooted)
    }

    fn discard_environment(&self, request: HelperRequest) -> impl Future<Output = ()> + Send {
        (**self).discard_environment(request)
    }
}

/// Used until a platform adapter is installed: every operation fails as
/// unsupported, so nothing runs by accident.
pub struct NoRuntime;

impl RuntimeHelper for NoRuntime {
    async fn call(&self, _request: HelperRequest) -> HelperResponse {
        HelperResponse::Failed {
            code: FailureCode::Unsupported,
            retryable: false,
            diagnostic: None,
        }
    }
}

#[cfg(unix)]
pub use socket::{SocketHelper, serve};

#[cfg(unix)]
mod socket {
    use std::{path::PathBuf, sync::Arc, time::Duration};

    use anyhow::Result;
    use gridops_core::fleet::protocol::{outcomes::FailureCode, primitives::parse_json};
    use tokio::{
        io::{AsyncBufReadExt as _, AsyncRead, AsyncReadExt as _, AsyncWriteExt as _, BufReader},
        net::{UnixListener, UnixStream},
    };

    use super::{HelperRequest, HelperResponse, MAX_MESSAGE_BYTES, ObservedBackend, RuntimeHelper};

    /// The one request that isn't an operation: list execution backends.
    const BACKENDS: &[u8] = br#""backends""#;

    /// Sandbox commands may run for five minutes; the socket allows a margin.
    const CALL_TIMEOUT: Duration = Duration::from_secs(330);

    /// The agent's side of the socket.
    pub struct SocketHelper {
        path: PathBuf,
    }

    impl SocketHelper {
        pub const fn new(path: PathBuf) -> Self {
            Self { path }
        }

        async fn exchange<T: serde::de::DeserializeOwned>(&self, mut line: Vec<u8>) -> Result<T> {
            let mut stream = UnixStream::connect(&self.path).await?;
            line.push(b'\n');
            stream.write_all(&line).await?;
            let response = read_line(&mut BufReader::new(stream)).await?;
            Ok(parse_json(&response, MAX_MESSAGE_BYTES)?)
        }
    }

    impl RuntimeHelper for SocketHelper {
        async fn call(&self, request: HelperRequest) -> HelperResponse {
            let Ok(line) = serde_json::to_vec(&request) else {
                return unavailable();
            };
            match tokio::time::timeout(CALL_TIMEOUT, self.exchange(line)).await {
                Ok(Ok(response)) => response,
                Ok(Err(error)) => {
                    tracing::warn!(%error, "runtime helper call failed");
                    unavailable()
                }
                Err(_) => unavailable(),
            }
        }

        async fn backends(&self) -> Vec<ObservedBackend> {
            tokio::time::timeout(Duration::from_secs(30), self.exchange(BACKENDS.to_vec()))
                .await
                .ok()
                .and_then(Result::ok)
                .unwrap_or_default()
        }
    }

    /// The helper's side: one request and one response per connection.
    /// Unparseable or oversized requests are refused without reaching the
    /// runtime.
    pub async fn serve<H: RuntimeHelper + 'static>(
        listener: UnixListener,
        helper: Arc<H>,
    ) -> Result<()> {
        loop {
            let (stream, _) = listener.accept().await?;
            let helper = Arc::clone(&helper);
            tokio::spawn(async move {
                let (read, mut write) = stream.into_split();
                let response = match read_line(&mut BufReader::new(read)).await {
                    Ok(line) if line == BACKENDS => {
                        if let Ok(mut line) = serde_json::to_vec(&helper.backends().await) {
                            line.push(b'\n');
                            let _ = write.write_all(&line).await;
                        }
                        return;
                    }
                    Ok(line) => match parse_json::<HelperRequest>(&line, MAX_MESSAGE_BYTES) {
                        Ok(request) => helper.call(request).await,
                        Err(_) => HelperResponse::Failed {
                            code: FailureCode::Configuration,
                            retryable: false,
                            diagnostic: None,
                        },
                    },
                    Err(_) => return,
                };
                if let Ok(mut line) = serde_json::to_vec(&response) {
                    line.push(b'\n');
                    let _ = write.write_all(&line).await;
                }
            });
        }
    }

    async fn read_line<R: AsyncRead + Unpin>(reader: &mut BufReader<R>) -> Result<Vec<u8>> {
        let mut line = Vec::new();
        let limit = u64::try_from(MAX_MESSAGE_BYTES + 1)?;
        reader.take(limit).read_until(b'\n', &mut line).await?;
        anyhow::ensure!(
            line.last() == Some(&b'\n'),
            "helper message is unterminated or too large"
        );
        line.pop();
        Ok(line)
    }

    const fn unavailable() -> HelperResponse {
        HelperResponse::Failed {
            code: FailureCode::Dependency,
            retryable: true,
            diagnostic: None,
        }
    }
}
