use std::{
    collections::HashMap,
    env,
    ffi::{OsStr, OsString},
    path::{Path as FsPath, PathBuf},
    process::Stdio,
    str::FromStr,
    sync::Arc,
    time::Duration,
};

use anyhow::{Context as _, Result};
use axum::{
    Json, Router,
    body::Body,
    extract::{FromRequestParts, Path, Query, State},
    http::{StatusCode, header, request::Parts},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use chrono::{SecondsFormat, Utc};
use futures_util::{StreamExt as _, stream};
use secrecy::{ExposeSecret as _, SecretString};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use subtle::ConstantTimeEq as _;
use tokio::{
    fs::{self, File},
    io::{AsyncReadExt as _, AsyncSeekExt as _, AsyncWriteExt as _},
    process::Command,
    sync::{Mutex, RwLock},
};
use tower_http::{catch_panic::CatchPanicLayer, timeout::TimeoutLayer, trace::TraceLayer};
use tracing_subscriber::{EnvFilter, layer::SubscriberExt as _, util::SubscriberInitExt as _};

mod gitlab;

#[derive(Clone)]
struct AgentState {
    token: SecretString,
    tart: Tart,
    /// `ps`, to find VMs other software runs on the Mac.
    ps_binary: PathBuf,
    home: PathBuf,
    runner_root: String,
    bitbucket_runner_root: String,
    /// The guest path of `gitlab-runner` in a GitLab runner's VM (#142).
    gitlab_runner_binary: String,
    network_mode: NetworkMode,
    limits: AgentLimits,
    /// How long a VM start waits for one of the Mac's two VM slots.
    vm_slot_wait: VmSlotWait,
    /// VM runners currently waiting for a slot, so they can be listed as such.
    slot_waiters: SlotWaiters,
    records: Arc<RwLock<HashMap<String, TartRecord>>>,
    provision_lock: Arc<Mutex<()>>,
    /// Liveness of natively executed runners, keyed by record id. Populated when
    /// a runner is spawned and updated by its waiter task; a record without an
    /// entry is one this process did not start (an agent restart, say) and is
    /// reported as missing so the control plane reprovisions it.
    native: Arc<RwLock<HashMap<String, NativeProcess>>>,
    /// Serialises actions-runner release downloads so concurrent provisioning
    /// shares one extraction instead of racing on the same directory.
    release_lock: Arc<Mutex<()>>,
}

/// How the agent runs Tart: the binary, and the PATH each Tart process gets.
///
/// Tart runs `softnet` by looking it up on its own PATH, and launchd gives a
/// job that sets no PATH only the system directories, where Homebrew never
/// installs. So every Tart process gets a PATH that starts with Tart's own
/// directory and Softnet's, whatever PATH the agent itself was started with.
#[derive(Clone, Debug)]
struct Tart {
    binary: PathBuf,
    path: OsString,
    softnet: Option<PathBuf>,
}

/// Where Homebrew links binaries on Apple silicon and on Intel Macs.
const HOMEBREW_BIN_DIRS: [&str; 2] = ["/opt/homebrew/bin", "/usr/local/bin"];

/// launchd's PATH for a job that sets none.
const LAUNCHD_DEFAULT_PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";

impl Tart {
    fn new(binary: PathBuf, inherited: Option<&OsStr>) -> Self {
        let search = tart_child_path(&binary, None, inherited);
        let softnet = find_softnet(
            env::split_paths(&search).chain(HOMEBREW_BIN_DIRS.iter().map(PathBuf::from)),
        );
        let path = tart_child_path(&binary, softnet.as_deref(), inherited);
        Self {
            binary,
            path,
            softnet,
        }
    }

    /// A command for the Tart binary, with the PATH Tart needs. Every Tart
    /// process the agent starts is made here.
    fn command(&self) -> Command {
        let mut command = Command::new(&self.binary);
        command.env("PATH", &self.path);
        command
    }
}

/// The PATH for a Tart process: the directory of the Tart binary, then the
/// directory of the Softnet binary when one was found, then the inherited
/// PATH (launchd's default when there is none), each directory once.
///
/// A directory that is relative or contains a colon is left out: the first
/// would depend on the working directory, the second cannot be written in a
/// PATH. Empty inherited entries, which mean the working directory, are
/// dropped too.
fn tart_child_path(
    tart_binary: &FsPath,
    softnet: Option<&FsPath>,
    inherited: Option<&OsStr>,
) -> OsString {
    let usable_parent = |binary: &FsPath| {
        binary
            .parent()
            .filter(|dir| dir.is_absolute() && !dir.as_os_str().as_encoded_bytes().contains(&b':'))
            .map(FsPath::to_path_buf)
    };
    let mut inherited = inherited
        .map(|path| {
            env::split_paths(path)
                .filter(|entry| !entry.as_os_str().is_empty())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if inherited.is_empty() {
        inherited = env::split_paths(LAUNCHD_DEFAULT_PATH).collect();
    }
    let mut entries = Vec::<PathBuf>::new();
    for entry in usable_parent(tart_binary)
        .into_iter()
        .chain(softnet.and_then(usable_parent))
        .chain(inherited)
    {
        // Path equality ignores trailing slashes and `.` components.
        if !entries.contains(&entry) {
            entries.push(entry);
        }
    }
    let mut path = OsString::new();
    for (index, entry) in entries.iter().enumerate() {
        if index > 0 {
            path.push(":");
        }
        path.push(entry);
    }
    path
}

/// The first executable file named `softnet` in the given absolute
/// directories, as Tart would find it on a PATH made of them.
fn find_softnet(dirs: impl IntoIterator<Item = PathBuf>) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt as _;
    dirs.into_iter()
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join("softnet"))
        .find(|candidate| {
            std::fs::metadata(candidate)
                .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        })
}

#[derive(Clone, Copy, Debug)]
struct NativeProcess {
    pid: u32,
    exited: bool,
}

/// Disk a native runner must be able to claim: the staged actions-runner plus
/// room for a checkout and build output. Far below the reserve a VM clone needs.
const NATIVE_MIN_FREE_DISK_MB: u64 = 5_120;

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "lowercase")]
enum NetworkMode {
    Nat,
    Softnet,
}

#[derive(Clone, Debug)]
struct AgentLimits {
    cpu_budget: f64,
    memory_budget_mb: i64,
    max_runners: usize,
    min_free_disk_mb: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct TartRecord {
    id: String,
    runner_id: String,
    pool_id: String,
    name: String,
    /// Empty for natively executed runners, which have no VM.
    vm_name: String,
    /// Empty for natively executed runners, which have no image to clone.
    image: String,
    cpu_limit: f64,
    memory_limit_mb: i64,
    created_at: String,
    /// "vm" or "native". Defaulted so records written before native execution
    /// existed continue to load as VM runners.
    #[serde(default = "default_runtime")]
    runtime: String,
    /// Filesystem root of a native runner's private actions-runner instance.
    #[serde(default)]
    root: Option<String>,
    /// The request's platform, "github", "bitbucket" or "gitlab". Records
    /// written before #142 have none and are treated as non-GitLab; it is not
    /// defaulted, because those records include Bitbucket runners.
    #[serde(default)]
    platform: Option<String>,
    /// The guest runner script's exit status, once its `tart exec` has ended
    /// with one (#142). The listing turns a GitLab runner's into `exitReason`.
    #[serde(default)]
    exit_code: Option<i32>,
}

fn default_runtime() -> String {
    "vm".into()
}

impl TartRecord {
    fn is_native(&self) -> bool {
        self.runtime == "native"
    }
}

#[derive(Clone, Debug, Deserialize)]
#[allow(non_snake_case)]
struct TartVm {
    Name: String,
    State: String,
}

#[derive(Clone, Copy, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct CapacityUsage {
    active_runners: usize,
    cpu: f64,
    memory_mb: i64,
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[allow(clippy::struct_field_names)]
struct DiskCapacity {
    total_mb: u64,
    available_mb: u64,
    minimum_free_mb: u64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProvisionRunner {
    runner_id: String,
    pool_id: String,
    name: String,
    image: String,
    mode: String,
    provider: String,
    #[serde(default = "default_platform")]
    platform: String,
    jit_config: Option<String>,
    bitbucket: Option<BitbucketBootstrap>,
    bitbucket_oauth_client_secret: Option<String>,
    cpu_limit: f64,
    memory_limit_mb: i64,
    /// "vm" clones a Tart VM per job; "native" runs the actions runner directly
    /// on this host. Defaulted so older control planes keep getting VMs.
    #[serde(default = "default_runtime")]
    runtime: String,
    /// A GitLab runner's non-secret bootstrap (#137 R2-1).
    #[serde(default)]
    gitlab: Option<GitlabBootstrap>,
    /// The secret `glrt-` GitLab runner token, handled like `jit_config`:
    /// never logged, never in VM env or args. This struct derives `Debug`, so
    /// the GitLab path never formats a request.
    #[serde(default)]
    gitlab_runner_token: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BitbucketBootstrap {
    account_uuid: String,
    repository_uuid: Option<String>,
    runner_uuid: String,
    oauth_client_id: String,
}

/// Where a GitLab runner registers and how long it waits for a job.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct GitlabBootstrap {
    url: String,
    wait_timeout_seconds: u32,
}

/// This crate's copy of `gridops_core::provisioning`'s GitLab runner token
/// prefix, exit codes and `exitReason` values (the Tart agent does not depend
/// on `gridops-core`). Keep the names and values equal to core's.
const GITLAB_RUNNER_TOKEN_PREFIX: &str = "glrt-";
const GITLAB_EXIT_COMPLETED: i32 = 0;
const GITLAB_EXIT_IDLE_EXPIRED: i32 = 75;
const GITLAB_EXIT_REGISTRATION_REFUSED: i32 = 77;
/// `EX_CONFIG`: the image has no `gitlab-runner` (`gitlab::runner_script`).
const GITLAB_EXIT_RUNNER_MISSING: i32 = 78;
const GITLAB_EXIT_REASONS: [(i32, &str); 4] = [
    (GITLAB_EXIT_COMPLETED, "completed"),
    (GITLAB_EXIT_IDLE_EXPIRED, "idle_expired"),
    (GITLAB_EXIT_REGISTRATION_REFUSED, "registration_refused"),
    (GITLAB_EXIT_RUNNER_MISSING, "runner_missing"),
];

fn default_platform() -> String {
    "github".into()
}

impl ProvisionRunner {
    fn is_native(&self) -> bool {
        self.runtime == "native"
    }

    fn validate(&self) -> Result<(), AgentError> {
        if self.provider != "tart" {
            return Err(AgentError::BadRequest(
                "This agent manages Tart macOS runners only.".into(),
            ));
        }
        if !matches!(self.runtime.as_str(), "vm" | "native") {
            return Err(AgentError::BadRequest(
                "Runner runtime must be vm or native.".into(),
            ));
        }
        // A native runner has nothing to clone, so an image is neither required
        // nor meaningful; a VM runner cannot be provisioned without one.
        let image_invalid = if self.is_native() {
            self.image.len() > 512
        } else {
            self.image.trim().is_empty() || self.image.len() > 512
        };
        if self.runner_id.is_empty()
            || self.runner_id.len() > 128
            || self.pool_id.is_empty()
            || self.pool_id.len() > 128
            || !valid_name(&self.name)
            || image_invalid
        {
            return Err(AgentError::BadRequest(
                "Runner identity or Tart image is invalid.".into(),
            ));
        }
        if self.is_native() && self.platform != "github" {
            return Err(AgentError::BadRequest(
                "Native macOS runners support GitHub only; Bitbucket and GitLab runners require \
                 a VM."
                    .into(),
            ));
        }
        match (self.platform.as_str(), self.mode.as_str()) {
            ("github", "ephemeral") => {
                if self.jit_config.as_ref().is_none_or(|value| {
                    !(20..=900_000).contains(&value.len()) || value.contains(['\n', '\r'])
                }) {
                    return Err(AgentError::BadRequest(
                        "Runner JIT configuration is invalid.".into(),
                    ));
                }
            }
            ("bitbucket", "persistent") => {
                let valid_value = |value: &str| {
                    !value.is_empty() && value.len() <= 255 && !value.contains(['\n', '\r'])
                };
                if self.bitbucket.as_ref().is_none_or(|bootstrap| {
                    !valid_value(&bootstrap.account_uuid)
                        || bootstrap
                            .repository_uuid
                            .as_deref()
                            .is_some_and(|value| !valid_value(value))
                        || !valid_value(&bootstrap.runner_uuid)
                        || !valid_value(&bootstrap.oauth_client_id)
                }) || self
                    .bitbucket_oauth_client_secret
                    .as_ref()
                    .is_none_or(|secret| {
                        !(20..=2_048).contains(&secret.len()) || secret.contains(['\n', '\r'])
                    })
                {
                    return Err(AgentError::BadRequest(
                        "Bitbucket macOS runner registration is invalid.".into(),
                    ));
                }
            }
            ("github", _) => {
                return Err(AgentError::BadRequest(
                    "Tart GitHub runners must be ephemeral.".into(),
                ));
            }
            ("bitbucket", _) => {
                return Err(AgentError::BadRequest(
                    "Bitbucket Tart runners must be persistent.".into(),
                ));
            }
            ("gitlab", "ephemeral") => gitlab::validate(self)?,
            ("gitlab", _) => {
                return Err(AgentError::BadRequest(
                    "GitLab Tart runners must be ephemeral.".into(),
                ));
            }
            _ => return Err(AgentError::BadRequest("Runner platform is invalid.".into())),
        }
        if !self.cpu_limit.is_finite()
            || self.cpu_limit <= 0.0
            || self.cpu_limit.fract() != 0.0
            || self.memory_limit_mb <= 0
        {
            return Err(AgentError::BadRequest(
                "Tart runners require whole CPU cores and positive memory.".into(),
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Deserialize)]
struct LogsQuery {
    #[serde(default)]
    follow: bool,
    tail: Option<String>,
}

struct AgentAuth;

impl FromRequestParts<AgentState> for AgentAuth {
    type Rejection = AgentError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AgentState,
    ) -> Result<Self, Self::Rejection> {
        let supplied = parts
            .headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("Bearer "))
            .ok_or(AgentError::Unauthorized)?;
        let expected = state.token.expose_secret();
        if supplied.len() != expected.len()
            || !bool::from(supplied.as_bytes().ct_eq(expected.as_bytes()))
        {
            return Err(AgentError::Unauthorized);
        }
        Ok(Self)
    }
}

#[derive(Debug)]
enum AgentError {
    Unauthorized,
    BadRequest(String),
    Conflict(String),
    Guardrail {
        code: &'static str,
        message: String,
    },
    /// The host could not do it now for a reason that is not a fault, but
    /// the request failed: a start that waited for a VM slot and got none.
    Unavailable {
        code: &'static str,
        message: String,
    },
    NotFound(String),
    Internal(anyhow::Error),
}

impl IntoResponse for AgentError {
    fn into_response(self) -> Response {
        let (status, code, message) = match self {
            Self::Unauthorized => (
                StatusCode::UNAUTHORIZED,
                "unauthorized",
                "Unauthorized".into(),
            ),
            Self::BadRequest(message) => (StatusCode::BAD_REQUEST, "bad_request", message),
            Self::Conflict(message) => (StatusCode::CONFLICT, "conflict", message),
            Self::Guardrail { code, message } => (StatusCode::TOO_MANY_REQUESTS, code, message),
            Self::Unavailable { code, message } => (StatusCode::SERVICE_UNAVAILABLE, code, message),
            Self::NotFound(message) => (StatusCode::NOT_FOUND, "not_found", message),
            Self::Internal(error) => {
                tracing::error!(error = ?error, "Tart agent request failed");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal_error",
                    "Tart agent request failed.".into(),
                )
            }
        };
        (status, Json(json!({ "code": code, "error": message }))).into_response()
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::registry()
        .with(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "gridops_tart_agent=info,tower_http=info".into()),
        )
        .with(tracing_subscriber::fmt::layer())
        .init();

    anyhow::ensure!(
        env::consts::OS == "macos",
        "gridops-tart-agent must run on macOS"
    );
    let token = load_agent_token().await?;
    let tart_binary = env::var_os("GRIDOPS_TART_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/opt/homebrew/bin/tart"));
    let home = env::var_os("GRIDOPS_TART_AGENT_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("/tmp"))
                .join(".gridops/tart-agent")
        });
    let runner_root = env::var("GRIDOPS_TART_RUNNER_ROOT")
        .unwrap_or_else(|_| "/Users/admin/actions-runner".into());
    anyhow::ensure!(
        valid_guest_path(&runner_root),
        "GRIDOPS_TART_RUNNER_ROOT is invalid"
    );
    let bitbucket_runner_root = env::var("GRIDOPS_TART_BITBUCKET_RUNNER_ROOT")
        .unwrap_or_else(|_| "/Users/admin/atlassian-bitbucket-pipelines-runner".into());
    anyhow::ensure!(
        valid_guest_path(&bitbucket_runner_root),
        "GRIDOPS_TART_BITBUCKET_RUNNER_ROOT is invalid"
    );
    let gitlab_runner_binary = env::var("GRIDOPS_TART_GITLAB_RUNNER_BINARY")
        .unwrap_or_else(|_| gitlab::DEFAULT_GITLAB_RUNNER_BINARY.into());
    anyhow::ensure!(
        valid_guest_path(&gitlab_runner_binary),
        "GRIDOPS_TART_GITLAB_RUNNER_BINARY is invalid"
    );
    let network_mode = match env::var("GRIDOPS_TART_NETWORK_MODE")
        .unwrap_or_else(|_| "softnet".into())
        .to_ascii_lowercase()
        .as_str()
    {
        "nat" => NetworkMode::Nat,
        "softnet" => NetworkMode::Softnet,
        _ => anyhow::bail!("GRIDOPS_TART_NETWORK_MODE must be nat or softnet"),
    };
    let limits = AgentLimits {
        cpu_budget: env_value("GRIDOPS_TART_CPU_BUDGET", 4.0)?,
        memory_budget_mb: env_value("GRIDOPS_TART_MEMORY_BUDGET_MB", 6_144)?,
        max_runners: env_value("GRIDOPS_TART_MAX_RUNNERS", DEFAULT_MAX_RUNNERS)?,
        min_free_disk_mb: env_value("GRIDOPS_TART_MIN_FREE_DISK_MB", 40_960)?,
    };
    anyhow::ensure!(
        limits.cpu_budget >= 1.0,
        "GRIDOPS_TART_CPU_BUDGET must be positive"
    );
    anyhow::ensure!(
        limits.memory_budget_mb >= 2_048,
        "GRIDOPS_TART_MEMORY_BUDGET_MB is too small"
    );
    anyhow::ensure!(
        (1..=100).contains(&limits.max_runners),
        "GRIDOPS_TART_MAX_RUNNERS must be 1-100"
    );
    let vm_slot_wait_seconds = env_value(
        "GRIDOPS_TART_VM_SLOT_WAIT_SECONDS",
        DEFAULT_VM_SLOT_WAIT_SECONDS,
    )?;
    let vm_slot_wait = vm_slot_wait_setting(vm_slot_wait_seconds)?;

    fs::create_dir_all(home.join("records")).await?;
    fs::create_dir_all(home.join("logs")).await?;
    fs::create_dir_all(home.join("native").join("releases")).await?;
    fs::create_dir_all(home.join("native").join("runners")).await?;
    let tart = Tart::new(tart_binary, env::var_os("PATH").as_deref());
    tracing::info!(
        binary = %tart.binary.display(),
        path = %tart.path.to_string_lossy(),
        softnet = ?tart.softnet,
        "Tart commands run with this PATH"
    );
    if matches!(network_mode, NetworkMode::Softnet) && tart.softnet.is_none() {
        tracing::warn!(
            "softnet was not found next to Tart, on PATH or in Homebrew's bin directories; \
             Tart cannot start VMs in softnet mode"
        );
    }
    let version = tart_output(&tart, ["--version"]).await?;
    let records = load_records(&home).await?;
    let state = AgentState {
        token: SecretString::from(token),
        tart,
        ps_binary: PathBuf::from("/bin/ps"),
        home,
        runner_root,
        bitbucket_runner_root,
        gitlab_runner_binary,
        network_mode,
        limits,
        vm_slot_wait,
        slot_waiters: SlotWaiters::default(),
        records: Arc::new(RwLock::new(records)),
        provision_lock: Arc::new(Mutex::new(())),
        native: Arc::new(RwLock::new(HashMap::new())),
        release_lock: Arc::new(Mutex::new(())),
    };
    let bind = env::var("GRIDOPS_TART_AGENT_BIND").unwrap_or_else(|_| "127.0.0.1:8790".into());
    tracing::info!(%bind, tart_version = version.trim(), ?network_mode, vm_slot_wait_seconds, "GridOps Tart agent starting");

    let app = Router::new()
        .route("/v1/health", get(health))
        .route("/v1/runners", get(list_runners).post(provision_runner))
        .route("/v1/runners/{runner_id}", delete(delete_runner))
        .route("/v1/runners/{runner_id}/logs", get(logs))
        .route("/v1/runners/{runner_id}/{action}", post(control_runner))
        .with_state(state)
        .layer(TimeoutLayer::with_status_code(
            StatusCode::REQUEST_TIMEOUT,
            Duration::from_mins(45),
        ))
        .layer(CatchPanicLayer::new())
        .layer(TraceLayer::new_for_http());
    let listener = tokio::net::TcpListener::bind(&bind).await?;
    axum::serve(listener, app).await?;
    Ok(())
}

async fn load_agent_token() -> Result<String> {
    if let Ok(token) = env::var("GRIDOPS_TART_AGENT_TOKEN")
        && !token.trim().is_empty()
    {
        anyhow::ensure!(
            token.len() >= 32,
            "Tart agent token must be at least 32 characters"
        );
        return Ok(token);
    }
    let path = env::var_os("GRIDOPS_TART_AGENT_TOKEN_FILE")
        .map(PathBuf::from)
        .context("GRIDOPS_TART_AGENT_TOKEN or GRIDOPS_TART_AGENT_TOKEN_FILE is required")?;
    let token = fs::read_to_string(&path)
        .await
        .with_context(|| format!("could not read {}", path.display()))?;
    let token = token.trim().to_owned();
    anyhow::ensure!(
        token.len() >= 32,
        "Tart agent token must be at least 32 characters"
    );
    Ok(token)
}

fn env_value<T>(name: &str, default: T) -> Result<T>
where
    T: FromStr,
    T::Err: std::error::Error + Send + Sync + 'static,
{
    env::var(name)
        .ok()
        .filter(|value| !value.trim().is_empty())
        .map_or(Ok(default), |value| {
            value.parse().with_context(|| format!("{name} is invalid"))
        })
}

async fn health(
    State(state): State<AgentState>,
    _auth: AgentAuth,
) -> Result<Json<Value>, AgentError> {
    let version = tart_output(&state.tart, ["--version"])
        .await
        .map_err(AgentError::Internal)?;
    let vms = tart_vms(&state).await?;
    let active = active_capacity(&state, &vms).await;
    let disk = disk_capacity(&state).await?;
    let processes = tart_run_process_list(&state).await;
    let vm_slots = vm_slot_usage(&*state.records.read().await, &vms, processes.as_deref());
    Ok(Json(json!({
        "status": "ok",
        "provider": "tart",
        "tartVersion": version.trim(),
        "networkMode": state.network_mode,
        // Capability advertisement: the control plane reads the host's real OS
        // and architecture from here rather than assuming them, which is what
        // lets a Linux control plane drive this agent correctly.
        "host": {
            "os": host_os_label(),
            "architecture": host_arch_label(),
            "runtimes": ["vm", "native"],
        },
        "capacity": {
            "cpuBudget": state.limits.cpu_budget,
            "memoryBudgetMb": state.limits.memory_budget_mb,
            "maxRunners": state.limits.max_runners,
            "active": active,
            "vmSlots": vm_slots,
        },
        "disk": disk,
    })))
}

async fn list_runners(
    State(state): State<AgentState>,
    _auth: AgentAuth,
) -> Result<Json<Value>, AgentError> {
    let vms = tart_vms(&state).await?;
    let native = state.native.read().await.clone();
    let records = state.records.read().await;
    let runners = records
        .values()
        .map(|record| {
            let (runtime_state, reported_status) = if record.is_native() {
                // A native runner this process did not start — an agent restart
                // orphaned it — is reported missing so the reconciler retires it
                // rather than waiting on a runner nothing is supervising.
                match native.get(&record.id) {
                    Some(process) if !process.exited => ("running", "running".to_owned()),
                    Some(_) => ("exited", "exited".to_owned()),
                    None => ("missing", "missing".to_owned()),
                }
            } else if let Some(since) = state.slot_waiters.since(&record.id) {
                // Cloned but not yet running: both of the Mac's VM slots are
                // taken and the start is waiting for one, as Docker reports a
                // container that exists but has not started.
                (
                    "created",
                    format!("waiting for a free macOS VM slot since {since}"),
                )
            } else {
                let vm_state = vms
                    .get(&record.vm_name)
                    .map(String::as_str)
                    .unwrap_or("missing");
                let mapped = match vm_state {
                    "running" => "running",
                    "suspended" => "paused",
                    "stopped" => "exited",
                    _ => "missing",
                };
                (mapped, vm_state.to_owned())
            };
            let mut runner = json!({
                "id": record.id,
                "names": [record.name],
                "image": record.image,
                "state": runtime_state,
                "status": reported_status,
                "labels": {
                    "io.gridops.managed": "true",
                    "io.gridops.runner-id": record.runner_id,
                    "io.gridops.pool-id": record.pool_id,
                    "io.gridops.mode": "ephemeral",
                    "io.gridops.provider": "tart",
                    "io.gridops.runtime": record.runtime.clone(),
                },
                "createdAt": record.created_at,
                "provider": "tart",
            });
            // Only an exited GitLab runner says why (#137 D15): the key is
            // absent, not null, for every other runner and for a status
            // outside the table.
            if runtime_state == "exited"
                && record.platform.as_deref() == Some("gitlab")
                && let Some(reason) = record.exit_code.and_then(gitlab::exit_reason)
            {
                runner["exitReason"] = reason.into();
            }
            runner
        })
        .collect::<Vec<_>>();
    Ok(Json(json!({ "runners": runners })))
}

async fn provision_runner(
    State(state): State<AgentState>,
    _auth: AgentAuth,
    Json(mut input): Json<ProvisionRunner>,
) -> Result<(StatusCode, Json<Value>), AgentError> {
    // The VM slot wait counts from here, so cloning is part of it.
    let request_started = tokio::time::Instant::now();
    input.validate()?;
    let _guard = state.provision_lock.lock().await;
    let vms = tart_vms(&state).await?;
    enforce_capacity(
        &state,
        &vms,
        input.cpu_limit,
        input.memory_limit_mb,
        input.is_native(),
    )
    .await?;
    if state
        .records
        .read()
        .await
        .values()
        .any(|record| record.name == input.name)
    {
        return Err(AgentError::Conflict(
            "A Tart runner with this name already exists.".into(),
        ));
    }

    let id = format!("tart-{}", uuid::Uuid::new_v4().simple());
    if input.is_native() {
        return provision_native(&state, &mut input, id).await;
    }
    let vm_name = format!("gridops-{}", input.name);
    if vms.contains_key(&vm_name) {
        return Err(AgentError::Conflict(
            "The Tart VM name is already in use.".into(),
        ));
    }
    let record = TartRecord {
        id: id.clone(),
        runner_id: input.runner_id.clone(),
        pool_id: input.pool_id.clone(),
        name: input.name.clone(),
        vm_name: vm_name.clone(),
        image: input.image.clone(),
        cpu_limit: input.cpu_limit,
        memory_limit_mb: input.memory_limit_mb,
        created_at: Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true),
        runtime: "vm".into(),
        root: None,
        platform: Some(input.platform.clone()),
        exit_code: None,
    };

    let result = async {
        tart_status(
            &state.tart,
            ["clone", input.image.as_str(), vm_name.as_str()],
        )
        .await?;
        let cpu = format!("{:.0}", input.cpu_limit);
        let memory = input.memory_limit_mb.to_string();
        tart_status(
            &state.tart,
            [
                "set",
                vm_name.as_str(),
                "--cpu",
                cpu.as_str(),
                "--memory",
                memory.as_str(),
            ],
        )
        .await?;
        persist_record(&state, &record).await?;
        state
            .records
            .write()
            .await
            .insert(id.clone(), record.clone());
        boot_vm(&state, &record, request_started).await?;
        let (script, bootstrap_secret) = match input.platform.as_str() {
            "github" => (
                runner_script(&state.runner_root),
                SecretString::from(
                    input
                        .jit_config
                        .take()
                        .context("validated JIT configuration disappeared")?,
                ),
            ),
            "bitbucket" => (
                bitbucket_runner_script(
                    &state.bitbucket_runner_root,
                    input
                        .bitbucket
                        .as_ref()
                        .context("validated Bitbucket bootstrap disappeared")?,
                ),
                SecretString::from(
                    input
                        .bitbucket_oauth_client_secret
                        .take()
                        .context("validated Bitbucket OAuth secret disappeared")?,
                ),
            ),
            "gitlab" => (
                gitlab::runner_script(
                    &state.gitlab_runner_binary,
                    input
                        .gitlab
                        .as_ref()
                        .context("validated GitLab bootstrap disappeared")?,
                ),
                SecretString::from(
                    input
                        .gitlab_runner_token
                        .take()
                        .context("validated GitLab runner token disappeared")?,
                ),
            ),
            _ => anyhow::bail!("validated runner platform disappeared"),
        };
        start_runner(&state, &record, &script, &bootstrap_secret).await?;
        Result::<()>::Ok(())
    }
    .await;

    if let Err(error) = result {
        tracing::error!(runner_id = %id, vm = %vm_name, error = ?error, "Tart runner provisioning failed");
        cleanup_vm(&state, &vm_name).await;
        state.records.write().await.remove(&id);
        let _ = fs::remove_file(record_path(&state, &id)).await;
        // Said plainly to the control plane, which records it as the runner's
        // failure reason and counts it like any other failed start.
        if let Some(no_slot) = error.downcast_ref::<NoVmSlot>() {
            return Err(AgentError::Unavailable {
                code: "vm_slot_unavailable",
                message: no_slot.to_string(),
            });
        }
        return Err(AgentError::Internal(error));
    }
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "id": id,
            "name": input.name,
            "state": "running",
            "createdAt": record.created_at,
        })),
    ))
}

/// Provisions a runner that executes directly on this host instead of inside a
/// VM. Each runner gets a private copy of the actions-runner release because the
/// runner keeps `.runner`, `.credentials`, `_diag` and `_work` in its own root —
/// concurrent instances cannot share one directory.
async fn provision_native(
    state: &AgentState,
    input: &mut ProvisionRunner,
    id: String,
) -> Result<(StatusCode, Json<Value>), AgentError> {
    let jit_config = input
        .jit_config
        .take()
        .ok_or_else(|| AgentError::BadRequest("Runner JIT configuration is required.".into()))
        .map(SecretString::from)?;
    let release = ensure_runner_release(state)
        .await
        .map_err(AgentError::Internal)?;
    let root = state.home.join("native").join("runners").join(&id);
    let record = TartRecord {
        id: id.clone(),
        runner_id: input.runner_id.clone(),
        pool_id: input.pool_id.clone(),
        name: input.name.clone(),
        vm_name: String::new(),
        image: String::new(),
        cpu_limit: input.cpu_limit,
        memory_limit_mb: input.memory_limit_mb,
        created_at: Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true),
        runtime: "native".into(),
        root: Some(root.to_string_lossy().into_owned()),
        platform: Some(input.platform.clone()),
        exit_code: None,
    };

    let result = async {
        clone_runner_release(&release, &root).await?;
        persist_record(state, &record).await?;
        state
            .records
            .write()
            .await
            .insert(id.clone(), record.clone());
        start_native_runner(state, &record, &jit_config).await?;
        Result::<()>::Ok(())
    }
    .await;

    if let Err(error) = result {
        tracing::error!(runner_id = %id, error = ?error, "native runner provisioning failed");
        cleanup_native(state, &record).await;
        state.records.write().await.remove(&id);
        let _ = fs::remove_file(record_path(state, &id)).await;
        return Err(AgentError::Internal(error));
    }
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "id": id,
            "name": input.name,
            "state": "running",
            "createdAt": record.created_at,
        })),
    ))
}

/// Resolves the newest actions-runner release, downloading and verifying it if
/// it is not already cached. Fetching per provision is what keeps native runners
/// permanently current: GitHub rejects deprecated runner versions outright, and
/// a JIT runner cannot self-update.
async fn ensure_runner_release(state: &AgentState) -> Result<PathBuf> {
    let _guard = state.release_lock.lock().await;
    let releases = state.home.join("native").join("releases");
    match resolve_latest_runner_release().await {
        Ok(release) => {
            let target = releases.join(&release.version);
            if fs::try_exists(target.join("run.sh")).await.unwrap_or(false) {
                return Ok(target);
            }
            download_runner_release(&release, &target)
                .await
                .with_context(|| format!("could not install actions-runner {}", release.version))?;
            Ok(target)
        }
        // A network blip should not fail provisioning when a usable runner is
        // already on disk; the next provision re-checks for a newer release.
        Err(error) => {
            let cached = newest_cached_release(&releases).await?;
            match cached {
                Some(path) => {
                    tracing::warn!(error = ?error, path = %path.display(), "could not resolve the latest actions-runner release; using the cached one");
                    Ok(path)
                }
                None => Err(error.context("no actions-runner release is cached on this host")),
            }
        }
    }
}

struct RunnerRelease {
    version: String,
    url: String,
    digest: Option<String>,
}

async fn resolve_latest_runner_release() -> Result<RunnerRelease> {
    let client = reqwest::Client::builder()
        .user_agent("GridOps tart agent")
        .timeout(Duration::from_secs(30))
        .build()?;
    let release = client
        .get("https://api.github.com/repos/actions/runner/releases/latest")
        .header(header::ACCEPT, "application/vnd.github+json")
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    let version = release
        .get("tag_name")
        .and_then(Value::as_str)
        .map(|tag| tag.trim_start_matches('v').to_owned())
        .context("actions-runner release is missing a tag")?;
    anyhow::ensure!(
        !version.is_empty()
            && version
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-')),
        "actions-runner release tag is malformed"
    );
    let asset_name = format!(
        "actions-runner-{}-{}-{version}.tar.gz",
        runner_platform_slug(),
        host_runner_arch()
    );
    let asset = release
        .get("assets")
        .and_then(Value::as_array)
        .and_then(|assets| {
            assets.iter().find(|asset| {
                asset.get("name").and_then(Value::as_str) == Some(asset_name.as_str())
            })
        })
        .with_context(|| format!("actions-runner release has no {asset_name} asset"))?;
    Ok(RunnerRelease {
        version,
        url: asset
            .get("browser_download_url")
            .and_then(Value::as_str)
            .context("actions-runner asset has no download URL")?
            .to_owned(),
        digest: asset
            .get("digest")
            .and_then(Value::as_str)
            .and_then(|digest| digest.strip_prefix("sha256:"))
            .map(ToOwned::to_owned),
    })
}

async fn download_runner_release(release: &RunnerRelease, target: &FsPath) -> Result<()> {
    let staging = target.with_extension("partial");
    let _ = fs::remove_dir_all(&staging).await;
    fs::create_dir_all(&staging).await?;
    let client = reqwest::Client::builder()
        .user_agent("GridOps tart agent")
        .timeout(Duration::from_mins(10))
        .build()?;
    let archive = client
        .get(&release.url)
        .send()
        .await?
        .error_for_status()?
        .bytes()
        .await?;
    if let Some(expected) = &release.digest {
        use sha2::Digest as _;
        let actual = hex::encode(sha2::Sha256::digest(&archive));
        anyhow::ensure!(
            actual.eq_ignore_ascii_case(expected),
            "actions-runner archive digest mismatch (expected {expected}, got {actual})"
        );
    } else {
        tracing::warn!(
            version = %release.version,
            "actions-runner release published no digest; skipping checksum verification"
        );
    }
    let tarball = staging.join("actions-runner.tar.gz");
    fs::write(&tarball, &archive).await?;
    let status = Command::new("/usr/bin/tar")
        .arg("-xzf")
        .arg(&tarball)
        .arg("-C")
        .arg(&staging)
        .status()
        .await?;
    anyhow::ensure!(
        status.success(),
        "could not extract the actions-runner archive"
    );
    fs::remove_file(&tarball).await?;
    anyhow::ensure!(
        fs::try_exists(staging.join("run.sh"))
            .await
            .unwrap_or(false),
        "actions-runner archive did not contain run.sh"
    );
    let _ = fs::remove_dir_all(target).await;
    fs::rename(&staging, target).await?;
    tracing::info!(version = %release.version, path = %target.display(), "installed actions-runner release");
    Ok(())
}

async fn newest_cached_release(releases: &FsPath) -> Result<Option<PathBuf>> {
    let mut entries = fs::read_dir(releases).await?;
    let mut newest: Option<(std::time::SystemTime, PathBuf)> = None;
    while let Some(entry) = entries.next_entry().await? {
        let path = entry.path();
        if !fs::try_exists(path.join("run.sh")).await.unwrap_or(false) {
            continue;
        }
        let modified = entry.metadata().await?.modified()?;
        if newest
            .as_ref()
            .is_none_or(|(current, _)| modified > *current)
        {
            newest = Some((modified, path));
        }
    }
    Ok(newest.map(|(_, path)| path))
}

/// Copies a cached release into a runner's private root. `cp -c` asks APFS for a
/// copy-on-write clone, so concurrent runners cost almost no additional space.
async fn clone_runner_release(release: &FsPath, root: &FsPath) -> Result<()> {
    let _ = fs::remove_dir_all(root).await;
    if let Some(parent) = root.parent() {
        fs::create_dir_all(parent).await?;
    }
    let cloned = Command::new("/bin/cp")
        .arg("-Rc")
        .arg(release)
        .arg(root)
        .status()
        .await;
    let cloned = matches!(cloned, Ok(status) if status.success());
    if !cloned {
        let _ = fs::remove_dir_all(root).await;
        let status = Command::new("/bin/cp")
            .arg("-R")
            .arg(release)
            .arg(root)
            .status()
            .await?;
        anyhow::ensure!(
            status.success(),
            "could not stage the actions-runner release"
        );
    }
    Ok(())
}

async fn start_native_runner(
    state: &AgentState,
    record: &TartRecord,
    bootstrap_secret: &SecretString,
) -> Result<()> {
    let root = record
        .root
        .as_deref()
        .context("native runner record has no root")?;
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path(state, &record.id))?;
    let error_log = log.try_clone()?;
    let mut command = Command::new("/bin/bash");
    command
        .args(["-lc", runner_script(root).as_str()])
        .stdin(Stdio::piped())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(error_log));
    // Its own process group, so stopping a runner takes the whole tree — bash,
    // run.sh, and the listener — rather than orphaning the listener.
    #[cfg(unix)]
    command.process_group(0);
    let mut child = command.spawn()?;
    let pid = child.id().context("native runner process has no pid")?;
    let mut stdin = child
        .stdin
        .take()
        .context("native runner stdin was unavailable")?;
    stdin
        .write_all(bootstrap_secret.expose_secret().as_bytes())
        .await?;
    stdin.write_all(b"\n").await?;
    stdin.shutdown().await?;
    state
        .native
        .write()
        .await
        .insert(record.id.clone(), NativeProcess { pid, exited: false });
    let native = Arc::clone(&state.native);
    let id = record.id.clone();
    let name = record.name.clone();
    tokio::spawn(async move {
        let status = child.wait().await;
        tracing::info!(runner = %name, ?status, "native runner process exited");
        if let Some(process) = native.write().await.get_mut(&id) {
            process.exited = true;
        }
    });
    Ok(())
}

async fn cleanup_native(state: &AgentState, record: &TartRecord) {
    if let Some(process) = state.native.read().await.get(&record.id).copied()
        && !process.exited
    {
        // Negative pid targets the process group created in start_native_runner.
        let _ = Command::new("/bin/kill")
            .arg("-TERM")
            .arg(format!("-{}", process.pid))
            .status()
            .await;
    }
    state.native.write().await.remove(&record.id);
    if let Some(root) = &record.root {
        let _ = fs::remove_dir_all(root).await;
    }
}

fn runner_platform_slug() -> &'static str {
    if cfg!(target_os = "macos") {
        "osx"
    } else {
        "linux"
    }
}

fn host_runner_arch() -> &'static str {
    match std::env::consts::ARCH {
        "aarch64" => "arm64",
        "x86_64" => "x64",
        other => other,
    }
}

fn host_os_label() -> &'static str {
    if cfg!(target_os = "macos") {
        "macOS"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else {
        std::env::consts::OS
    }
}

fn host_arch_label() -> &'static str {
    match std::env::consts::ARCH {
        "aarch64" => "ARM64",
        "x86_64" => "X64",
        other => other,
    }
}

async fn control_runner(
    State(state): State<AgentState>,
    Path((runner_id, action)): Path<(String, String)>,
    _auth: AgentAuth,
) -> Result<Json<Value>, AgentError> {
    let record = record(&state, &runner_id).await?;
    match action.as_str() {
        "stop" if record.is_native() => {
            cleanup_native(&state, &record).await;
            Ok(Json(json!({ "status": "stopped" })))
        }
        "stop" => {
            let _ = tart_status(&state.tart, ["stop", record.vm_name.as_str()]).await;
            Ok(Json(json!({ "status": "stopped" })))
        }
        "start" | "restart" | "pause" | "resume" => Err(AgentError::Conflict(
            "Ephemeral Tart runners cannot be restarted or suspended; rebuild the runner instead."
                .into(),
        )),
        _ => Err(AgentError::BadRequest("Runner action is invalid.".into())),
    }
}

async fn delete_runner(
    State(state): State<AgentState>,
    Path(runner_id): Path<String>,
    _auth: AgentAuth,
) -> Result<Json<Value>, AgentError> {
    let record = record(&state, &runner_id).await?;
    if record.is_native() {
        cleanup_native(&state, &record).await;
    } else {
        cleanup_vm(&state, &record.vm_name).await;
    }
    state.records.write().await.remove(&runner_id);
    match fs::remove_file(record_path(&state, &runner_id)).await {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(AgentError::Internal(error.into())),
    }
    Ok(Json(json!({ "status": "deleted" })))
}

async fn logs(
    State(state): State<AgentState>,
    Path(runner_id): Path<String>,
    Query(query): Query<LogsQuery>,
    _auth: AgentAuth,
) -> Result<Response, AgentError> {
    record(&state, &runner_id).await?;
    let tail = query.tail.unwrap_or_else(|| "500".into());
    if tail != "all" && !tail.parse::<usize>().is_ok_and(|value| value <= 100_000) {
        return Err(AgentError::BadRequest(
            "Log tail must be all or a number from 0 to 100000.".into(),
        ));
    }
    let path = log_path(&state, &runner_id);
    let initial = read_log_tail(&path, &tail).await?;
    if !query.follow {
        return Ok(text_response(Body::from(initial)));
    }
    let offset = fs::metadata(&path)
        .await
        .map_or(0, |metadata| metadata.len());
    let follow = stream::unfold((path, offset), |(path, mut offset)| async move {
        loop {
            if let Ok(mut file) = File::open(&path).await
                && file.seek(std::io::SeekFrom::Start(offset)).await.is_ok()
            {
                let mut bytes = Vec::new();
                if file.read_to_end(&mut bytes).await.is_ok() && !bytes.is_empty() {
                    offset = offset.saturating_add(u64::try_from(bytes.len()).unwrap_or(u64::MAX));
                    return Some((Ok::<_, std::io::Error>(bytes), (path, offset)));
                }
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    });
    let initial_stream = stream::once(async move { Ok::<_, std::io::Error>(initial) });
    Ok(text_response(Body::from_stream(
        initial_stream.chain(follow),
    )))
}

fn text_response(body: Body) -> Response {
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
            (header::HeaderName::from_static("x-accel-buffering"), "no"),
        ],
        body,
    )
        .into_response()
}

/// Most VMs macOS runs at once on one Mac, counting every VM on it, including
/// those other software started. Only used in messages: the limit itself is
/// learnt from the Virtualization framework refusing a VM.
const MACOS_VM_SLOTS: &str = "two";

/// What the Virtualization framework says, through `tart run`, when all of the
/// Mac's VM slots are taken. Matched in lower case.
const VM_SLOT_LIMIT_ERROR: &str = "the number of vms exceeds the system limit";

/// How long the runner manager waits for this agent to start a VM runner
/// (`TART_PROVISION_TIMEOUT` in the manager). After that the start fails as a
/// timeout, whatever the agent would have said, so the whole start has to
/// finish inside it.
const MANAGER_TART_START_TIMEOUT: Duration = Duration::from_mins(15);

/// How long a booted VM's guest agent has to answer.
const GUEST_BOOT_TIMEOUT: Duration = Duration::from_mins(3);

/// Kept back, after a VM boots, for starting the runner in it, and for the
/// manager's own part of the request: waiting for its turn and the network.
const START_ALLOWANCE: Duration = Duration::from_mins(2);

/// `GRIDOPS_TART_MAX_RUNNERS` when it is not set: macOS runs two macOS VMs at
/// once, and the runner manager arbitrates them between pools and other
/// software (the "macOS VM slots on the Tart host" setting), so this cap does
/// not need to hold `GridOps` to one of them.
const DEFAULT_MAX_RUNNERS: usize = 2;

/// `GRIDOPS_TART_VM_SLOT_WAIT_SECONDS` when it is not set. The runner manager
/// admits a VM start only while a slot is free and keeps the rest waiting in
/// its fair queue, so this wait only covers the race between admission and
/// `tart run` and VMs the agent cannot see; a short one keeps pools waiting in
/// that queue rather than in here.
const DEFAULT_VM_SLOT_WAIT_SECONDS: u64 = 60;

/// Longest `GRIDOPS_TART_VM_SLOT_WAIT_SECONDS`. The wait counts from the start
/// request, so it includes the clone. A slot can free up at its very end, and
/// the VM then still has to boot and the runner to start, all before the
/// manager stops listening: 600 + 180 + 120 = 900 seconds.
const MAX_VM_SLOT_WAIT_SECONDS: u64 = 600;

const _: () = assert!(
    MAX_VM_SLOT_WAIT_SECONDS + GUEST_BOOT_TIMEOUT.as_secs() + START_ALLOWANCE.as_secs()
        <= MANAGER_TART_START_TIMEOUT.as_secs(),
    "the longest VM slot wait must leave time to boot and start before the manager gives up"
);

/// The VM slot wait for `GRIDOPS_TART_VM_SLOT_WAIT_SECONDS`, refusing one the
/// manager would cut off: the start would then fail as an unexplained timeout
/// instead of saying that no slot became free.
fn vm_slot_wait_setting(seconds: u64) -> Result<VmSlotWait> {
    anyhow::ensure!(
        seconds <= MAX_VM_SLOT_WAIT_SECONDS,
        "GRIDOPS_TART_VM_SLOT_WAIT_SECONDS is {seconds}, but at most {MAX_VM_SLOT_WAIT_SECONDS} fits: the runner manager waits {} seconds for a Tart runner start, and after the wait the agent needs up to {} seconds to boot the VM and start the runner. Set it from 0 to {MAX_VM_SLOT_WAIT_SECONDS}.",
        MANAGER_TART_START_TIMEOUT.as_secs(),
        (GUEST_BOOT_TIMEOUT + START_ALLOWANCE).as_secs(),
    );
    Ok(VmSlotWait::from_seconds(seconds))
}

/// Whether `tart run`'s output says every VM slot on the Mac is taken.
fn vm_slot_limit_reached(output: &str) -> bool {
    output.to_ascii_lowercase().contains(VM_SLOT_LIMIT_ERROR)
}

/// How long, and how often, a VM start retries while the Mac's VM slots are
/// all taken. Another program's VMs hold a slot for as long as their job
/// runs, so a busy slot is a reason to wait, not a failed start.
#[derive(Clone, Copy, Debug)]
struct VmSlotWait {
    /// The longest total wait. Zero fails on the first busy slot.
    max_wait: Duration,
    /// The pause before the first retry; each later one doubles it...
    first_retry: Duration,
    /// ...up to this.
    max_retry: Duration,
}

impl VmSlotWait {
    fn from_seconds(seconds: u64) -> Self {
        Self {
            max_wait: Duration::from_secs(seconds),
            first_retry: Duration::from_secs(2),
            max_retry: Duration::from_secs(30),
        }
    }

    /// The pause before retry `retry`, counting from zero.
    fn delay(&self, retry: u32) -> Duration {
        self.first_retry
            .saturating_mul(2_u32.saturating_pow(retry))
            .min(self.max_retry)
    }
}

/// A VM start that waited the longest allowed for a VM slot and got none.
#[derive(Debug)]
struct NoVmSlot {
    waited_seconds: u64,
}

impl std::fmt::Display for NoVmSlot {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "no macOS VM slot became free within {} seconds; the Mac allows {MACOS_VM_SLOTS} VMs at once, including VMs of other software",
            self.waited_seconds
        )
    }
}

impl std::error::Error for NoVmSlot {}

/// How one attempt to boot a runner's VM went.
#[derive(Debug)]
enum BootOutcome {
    Booted,
    /// `tart run` was refused because every VM slot on the Mac is taken.
    SlotBusy,
    Failed(anyhow::Error),
}

#[derive(Debug)]
enum BootError {
    NoSlot(NoVmSlot),
    Failed(anyhow::Error),
}

/// Runs `attempt` until it boots, retrying with backoff while it finds every
/// VM slot taken, until `wait.max_wait` after `request_started`, when the
/// start request began: the clone before the first attempt counts towards
/// the wait, so the whole start stays inside the manager's limit. Any other
/// failure ends it at once. `waiting` is told before each pause how long the
/// start has taken so far.
async fn boot_when_slot_free<A, F, W>(
    wait: VmSlotWait,
    request_started: tokio::time::Instant,
    mut attempt: A,
    mut waiting: W,
) -> Result<(), BootError>
where
    A: FnMut() -> F,
    F: Future<Output = BootOutcome>,
    W: FnMut(Duration),
{
    let mut retry = 0_u32;
    loop {
        match attempt().await {
            BootOutcome::Booted => return Ok(()),
            BootOutcome::Failed(error) => return Err(BootError::Failed(error)),
            BootOutcome::SlotBusy => {
                let waited = request_started.elapsed();
                let Some(remaining) = wait
                    .max_wait
                    .checked_sub(waited)
                    .filter(|remaining| !remaining.is_zero())
                else {
                    return Err(BootError::NoSlot(NoVmSlot {
                        waited_seconds: wait.max_wait.as_secs(),
                    }));
                };
                waiting(waited);
                tokio::time::sleep(wait.delay(retry).min(remaining)).await;
                retry = retry.saturating_add(1);
            }
        }
    }
}

/// VM runners waiting for a free VM slot, by record id, with when they began.
#[derive(Clone, Debug, Default)]
struct SlotWaiters(Arc<std::sync::Mutex<HashMap<String, String>>>);

impl SlotWaiters {
    fn entries(&self) -> std::sync::MutexGuard<'_, HashMap<String, String>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Marks the runner as waiting until the returned guard is dropped, which
    /// also happens if the provisioning request is abandoned mid-wait.
    fn wait(&self, id: &str) -> SlotWaiter {
        self.entries()
            .entry(id.to_owned())
            .or_insert_with(|| Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true));
        SlotWaiter {
            waiters: self.clone(),
            id: id.to_owned(),
        }
    }

    fn since(&self, id: &str) -> Option<String> {
        self.entries().get(id).cloned()
    }

    #[cfg(test)]
    fn is_empty(&self) -> bool {
        self.entries().is_empty()
    }
}

struct SlotWaiter {
    waiters: SlotWaiters,
    id: String,
}

impl Drop for SlotWaiter {
    fn drop(&mut self) {
        self.waiters.entries().remove(&self.id);
    }
}

/// Boots the runner's cloned VM, waiting for a free VM slot when the Mac has
/// none, until the wait runs out counting from `request_started`. The clone
/// is kept while waiting; the caller deletes it on failure.
async fn boot_vm(
    state: &AgentState,
    record: &TartRecord,
    request_started: tokio::time::Instant,
) -> Result<()> {
    let mut waiter: Option<SlotWaiter> = None;
    let result = boot_when_slot_free(
        state.vm_slot_wait,
        request_started,
        || boot_vm_once(state, record),
        |waited| {
            if waiter.is_none() {
                tracing::info!(
                    runner = %record.name,
                    vm = %record.vm_name,
                    max_wait_seconds = state.vm_slot_wait.max_wait.as_secs(),
                    "every macOS VM slot on this Mac is in use (it allows {MACOS_VM_SLOTS}, including other software's VMs); waiting for one to become free"
                );
                waiter = Some(state.slot_waiters.wait(&record.id));
            } else {
                tracing::debug!(runner = %record.name, waited_seconds = waited.as_secs(), "still waiting for a free macOS VM slot");
            }
        },
    )
    .await;
    if waiter.take().is_some() && result.is_ok() {
        tracing::info!(runner = %record.name, vm = %record.vm_name, "a macOS VM slot became free; the VM started");
    }
    match result {
        Ok(()) => Ok(()),
        Err(BootError::NoSlot(no_slot)) => Err(no_slot.into()),
        Err(BootError::Failed(error)) => Err(error),
    }
}

/// One `tart run` of the runner's VM, followed until its guest agent answers
/// or the VM process exits first, which is how a refused start shows itself.
async fn boot_vm_once(state: &AgentState, record: &TartRecord) -> BootOutcome {
    let runtime_log = runtime_log_path(state, &record.id);
    let offset = fs::metadata(&runtime_log)
        .await
        .map_or(0, |metadata| metadata.len());
    let exited = match start_vm(state, record) {
        Ok(exited) => exited,
        Err(error) => return BootOutcome::Failed(error),
    };
    match wait_for_guest_agent(state, record, exited).await {
        GuestStart::Ready => BootOutcome::Booted,
        GuestStart::TimedOut => BootOutcome::Failed(anyhow::anyhow!(
            "Tart guest agent did not become ready within {} seconds",
            GUEST_BOOT_TIMEOUT.as_secs()
        )),
        GuestStart::VmExited(status) => {
            let output = read_log_from(&runtime_log, offset).await;
            if vm_slot_limit_reached(&output) {
                return BootOutcome::SlotBusy;
            }
            let status =
                status.map_or_else(|| "unknown status".to_owned(), |status| status.to_string());
            let output = output.trim();
            let tail = output
                .char_indices()
                .rev()
                .nth(999)
                .map_or(output, |(index, _)| &output[index..]);
            BootOutcome::Failed(anyhow::anyhow!(
                "tart run exited ({status}) before the guest agent became ready: {tail}"
            ))
        }
    }
}

fn runtime_log_path(state: &AgentState, id: &str) -> PathBuf {
    state.home.join("logs").join(format!("{id}.runtime.log"))
}

/// What was appended to `path` after `offset`, up to 64 KiB.
async fn read_log_from(path: &FsPath, offset: u64) -> String {
    let Ok(mut file) = File::open(path).await else {
        return String::new();
    };
    if file.seek(std::io::SeekFrom::Start(offset)).await.is_err() {
        return String::new();
    }
    let mut bytes = Vec::new();
    let _ = file.take(64 * 1_024).read_to_end(&mut bytes).await;
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Spawns `tart run` for the record's VM. The receiver resolves when that
/// process exits, with its status when it could be read.
fn start_vm(
    state: &AgentState,
    record: &TartRecord,
) -> Result<tokio::sync::oneshot::Receiver<Option<std::process::ExitStatus>>> {
    let stdout = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(runtime_log_path(state, &record.id))?;
    let stderr = stdout.try_clone()?;
    let mut command = state.tart.command();
    command
        .arg("run")
        .arg("--no-graphics")
        .arg("--no-audio")
        .arg("--no-clipboard");
    if matches!(state.network_mode, NetworkMode::Softnet) {
        command.arg("--net-softnet");
    }
    let mut child = command
        .arg(&record.vm_name)
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr))
        .spawn()?;
    let vm_name = record.vm_name.clone();
    let (exited_tx, exited) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let status = match child.wait().await {
            Ok(status) => {
                tracing::info!(%vm_name, %status, "Tart VM process exited");
                Some(status)
            }
            Err(error) => {
                tracing::warn!(%vm_name, error = ?error, "Tart VM process wait failed");
                None
            }
        };
        // Nobody is listening once the VM has booted.
        let _ = exited_tx.send(status);
    });
    Ok(exited)
}

enum GuestStart {
    Ready,
    TimedOut,
    /// The VM process ended before its guest agent answered.
    VmExited(Option<std::process::ExitStatus>),
}

async fn wait_for_guest_agent(
    state: &AgentState,
    record: &TartRecord,
    mut exited: tokio::sync::oneshot::Receiver<Option<std::process::ExitStatus>>,
) -> GuestStart {
    let deadline = tokio::time::Instant::now() + GUEST_BOOT_TIMEOUT;
    loop {
        let ready = state
            .tart
            .command()
            .args(["exec", record.vm_name.as_str(), "/usr/bin/true"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await
            .is_ok_and(|status| status.success());
        if ready {
            return GuestStart::Ready;
        }
        if tokio::time::Instant::now() >= deadline {
            return GuestStart::TimedOut;
        }
        tokio::select! {
            status = &mut exited => return GuestStart::VmExited(status.ok().flatten()),
            () = tokio::time::sleep(Duration::from_secs(2)) => {}
        }
    }
}

async fn start_runner(
    state: &AgentState,
    record: &TartRecord,
    script: &str,
    bootstrap_secret: &SecretString,
) -> Result<()> {
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path(state, &record.id))?;
    let error_log = log.try_clone()?;
    let mut child = state
        .tart
        .command()
        .args([
            "exec",
            "-i",
            record.vm_name.as_str(),
            "/bin/bash",
            "-lc",
            script,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(error_log))
        .spawn()?;
    let mut stdin = child
        .stdin
        .take()
        .context("Tart runner stdin was unavailable")?;
    stdin
        .write_all(bootstrap_secret.expose_secret().as_bytes())
        .await?;
    stdin.write_all(b"\n").await?;
    stdin.shutdown().await?;
    let state = state.clone();
    let id = record.id.clone();
    let vm_name = record.vm_name.clone();
    tokio::spawn(async move {
        let status = child.wait().await;
        tracing::info!(%vm_name, ?status, "macOS runner process exited");
        // `tart exec` exits with the guest script's status. It is recorded
        // before the VM is stopped, so a listing never sees the VM exited
        // without it. If the agent dies between the exec ending and this
        // write, nothing is recorded and the runner lists as exited with no
        // `exitReason`; that is the accepted outcome for that window.
        if let Some(code) = status
            .as_ref()
            .ok()
            .and_then(std::process::ExitStatus::code)
        {
            record_exit_code(&state, &id, code).await;
        }
        let _ = state
            .tart
            .command()
            .args(["stop", vm_name.as_str()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;
    });
    Ok(())
}

/// Sets a VM runner's exit status on its record, in memory and on disk, but
/// only while the record still exists: a delete that raced the runner's exit
/// has removed it, and the record must not come back. The file is written
/// under the records lock, so a delete cannot remove the record in between.
async fn record_exit_code(state: &AgentState, id: &str, code: i32) {
    let mut records = state.records.write().await;
    let Some(record) = records.get_mut(id) else {
        return;
    };
    record.exit_code = Some(code);
    if let Err(error) = persist_record(state, record).await {
        tracing::warn!(runner_id = %id, error = ?error, "could not record the runner's exit status");
    }
}

fn bitbucket_runner_script(runner_root: &str, bootstrap: &BitbucketBootstrap) -> String {
    let repository_argument = bootstrap
        .repository_uuid
        .as_ref()
        .map_or_else(String::new, |repository_uuid| {
            format!(" --repositoryUuid {}", shell_single_quote(repository_uuid))
        });
    format!(
        r#"set -euo pipefail
runner_root={runner_root}
if [ ! -x "$runner_root/bin/start.sh" ]; then
  printf 'GridOps macOS runner image is missing %s/bin/start.sh. Prepare the Bitbucket runner in this Tart base image first.\n' "$runner_root" >&2
  exit 78
fi
IFS= read -r GRIDOPS_BOOTSTRAP_SECRET
[ -n "$GRIDOPS_BOOTSTRAP_SECRET" ]
cd "$runner_root/bin"
exec ./start.sh --accountUuid {account_uuid}{repository_argument} --runnerUuid {runner_uuid} --OAuthClientId {oauth_client_id} --OAuthClientSecret "$GRIDOPS_BOOTSTRAP_SECRET" --runtime macos-bash --workingDirectory "$runner_root/temp""#,
        runner_root = shell_single_quote(runner_root),
        account_uuid = shell_single_quote(&bootstrap.account_uuid),
        runner_uuid = shell_single_quote(&bootstrap.runner_uuid),
        oauth_client_id = shell_single_quote(&bootstrap.oauth_client_id),
    )
}

/// One shell word for `value`, whatever it contains: an embedded `'` closes
/// the quotes, adds an escaped quote and reopens them (`'\''`).
fn shell_single_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}

fn runner_script(runner_root: &str) -> String {
    format!(
        r#"set -euo pipefail
runner_root='{runner_root}'
if [ ! -x "$runner_root/run.sh" ]; then
  printf 'GridOps macOS runner image is missing %s/run.sh. Prepare the Tart base image first.\n' "$runner_root" >&2
  exit 78
fi
cd "$runner_root"
IFS= read -r GRIDOPS_BOOTSTRAP_SECRET
[ -n "$GRIDOPS_BOOTSTRAP_SECRET" ]
runner_args=(--jitconfig "$GRIDOPS_BOOTSTRAP_SECRET")
unset GRIDOPS_BOOTSTRAP_SECRET
runner_diagnostics="$runner_root/_diag/gridops-runner-diagnostics.log"
mkdir -p "$runner_root/_diag"
./run.sh "${{runner_args[@]}}" >"$runner_diagnostics" 2>&1 &
runner_pid=$!
trap 'kill -TERM "$runner_pid" 2>/dev/null || true' TERM INT
forwarded_state=/tmp/gridops-forwarded-job-state
rm -rf "$forwarded_state"
mkdir -p "$forwarded_state"
flush_job_logs() {{
  for job_log in "$runner_root"/_diag/pages/*.log; do
    [ -f "$job_log" ] || continue
    state_file="$forwarded_state/$(basename "$job_log").offset"
    offset=0
    if [ -f "$state_file" ]; then read -r offset < "$state_file" || offset=0; fi
    size=$(wc -c < "$job_log" 2>/dev/null) || continue
    if [ "$size" -gt "$offset" ]; then
      if [ "$offset" -eq 0 ]; then printf '\n[GRIDOPS JOB LOG %s]\n' "$(basename "$job_log")"; fi
      head -c "$size" "$job_log" 2>/dev/null | tail -c "+$((offset + 1))" || true
      printf '%s\n' "$size" > "$state_file"
      # Record that work was actually observed. An ephemeral runner deletes
      # _diag/pages as it tears down, so the pages themselves are gone by exit
      # and cannot be used to decide whether a job ran.
      : > "$forwarded_state/.forwarded"
    fi
  done
}}
(
  while kill -0 "$runner_pid" 2>/dev/null; do flush_job_logs; sleep 0.1; done
  flush_job_logs
) &
forwarder_pid=$!
set +e
wait "$runner_pid"
runner_status=$?
set -e
wait "$forwarder_pid" 2>/dev/null || true
# A listener that exits without ever writing a job page failed before it could
# take work — a deprecated runner version, a revoked registration, a broken
# network. Its reason only exists in the diagnostics file, so surface the tail;
# otherwise the control plane sees a healthy runner that silently did nothing.
if [ ! -e "$forwarded_state/.forwarded" ]; then
  printf '\n[GRIDOPS] runner listener exited with status %s without accepting a job.\n' "$runner_status"
  tail -n 40 "$runner_diagnostics" 2>/dev/null || true
fi
exit "$runner_status""#,
    )
}

async fn enforce_capacity(
    state: &AgentState,
    vms: &HashMap<String, String>,
    cpu: f64,
    memory_mb: i64,
    native: bool,
) -> Result<(), AgentError> {
    let active = active_capacity(state, vms).await;
    let disk = disk_capacity(state).await?;
    // The disk reserve exists to leave room for a VM clone. A native runner
    // stages a few hundred megabytes, so holding it to a VM-sized reserve would
    // refuse runners the host has ample room for.
    let required_free_mb = if native {
        disk.minimum_free_mb.min(NATIVE_MIN_FREE_DISK_MB)
    } else {
        disk.minimum_free_mb
    };
    if disk.available_mb < required_free_mb {
        return Err(AgentError::Guardrail {
            code: "host_disk_guardrail",
            message: format!(
                "Runner provisioning stopped because only {} MB disk space remains; {required_free_mb} MB is reserved.",
                disk.available_mb
            ),
        });
    }
    if active.active_runners.saturating_add(1) > state.limits.max_runners
        || active.cpu + cpu > state.limits.cpu_budget + f64::EPSILON
        || active.memory_mb.saturating_add(memory_mb) > state.limits.memory_budget_mb
    {
        return Err(AgentError::Guardrail {
            code: "host_capacity_exhausted",
            message: format!(
                "Tart host budget would be exceeded (active: {} runners, {:.0} CPU, {} MB; requested: {:.0} CPU, {} MB).",
                active.active_runners, active.cpu, active.memory_mb, cpu, memory_mb
            ),
        });
    }
    Ok(())
}

async fn active_capacity(state: &AgentState, vms: &HashMap<String, String>) -> CapacityUsage {
    let native = state.native.read().await.clone();
    state
        .records
        .read()
        .await
        .values()
        .filter(|record| {
            if record.is_native() {
                // Native runners hold host capacity for as long as their process
                // is alive, so they count against the same budgets as VMs.
                native
                    .get(&record.id)
                    .is_some_and(|process| !process.exited)
            } else {
                vms.get(&record.vm_name)
                    .is_some_and(|status| matches!(status.as_str(), "running" | "suspended"))
            }
        })
        .fold(CapacityUsage::default(), |mut usage, record| {
            usage.active_runners += 1;
            usage.cpu += record.cpu_limit;
            usage.memory_mb = usage.memory_mb.saturating_add(record.memory_limit_mb);
            usage
        })
}

/// A macOS VM running on this Mac that this agent did not start. It takes one
/// of the Mac's VM slots all the same, so the control plane counts it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct ExternalVm {
    /// The VM's name as `tart run` was given it, or as Tart lists it.
    name: String,
    /// The user running it, when the process list says.
    user: Option<String>,
    /// How it was seen: `tart-process`, a `tart run` process of any user and
    /// any Tart home; or `tart-list`, a running VM in this agent's Tart home.
    source: &'static str,
}

/// Who holds the Mac's VM slots. The slot limit itself is the control plane's
/// (it is part of the host's budget in `GridOps`); this is what it counts.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct VmSlotUsage {
    /// Slots `GridOps`'s own VMs hold: VM runners whose VM is running. A clone
    /// that is waiting for a slot holds none.
    gridops: usize,
    /// The `GridOps` runner ids of those VMs, sorted. The manager holds a
    /// lease for a start until the start request returns, and the VM runs
    /// before that; with these it counts such a VM once, not for both (#101).
    runner_ids: Vec<String>,
    /// Running VMs other software started, sorted by name.
    external: Vec<ExternalVm>,
    /// `processes` when the process list was read, `tart-list` when only this
    /// agent's Tart home could be seen.
    detection: &'static str,
}

/// `tart run` options that take a value, so the value is not read as the VM.
const TART_RUN_VALUE_OPTIONS: &[&str] = &[
    "--dir",
    "--disk",
    "--rosetta",
    "--net-bridged",
    "--net-softnet-allow",
    "--net-softnet-block",
    "--net-softnet-expose",
    "--root-disk-opts",
    "--serial-path",
];

/// The `(user, VM name)` of every `tart run` in `ps -axww -o user=,args=`
/// output, once each: a shell that runs `tart run` lists the same VM again.
/// The VM is the last argument that is neither an option nor an option's value.
fn tart_run_processes(ps_output: &str) -> Vec<(String, String)> {
    let mut found = Vec::<(String, String)>::new();
    for line in ps_output.lines() {
        let mut words = line.split_whitespace();
        let Some(user) = words.next() else { continue };
        let words = words.collect::<Vec<_>>();
        let Some(tart) = words
            .iter()
            .position(|word| *word == "tart" || word.ends_with("/tart"))
        else {
            continue;
        };
        if words.get(tart + 1) != Some(&"run") {
            continue;
        }
        let mut vm = None;
        let mut takes_value = false;
        for word in &words[tart + 2..] {
            if takes_value {
                takes_value = false;
            } else if word.starts_with('-') {
                takes_value = !word.contains('=') && TART_RUN_VALUE_OPTIONS.contains(word);
            } else {
                vm = Some(*word);
            }
        }
        let Some(vm) = vm else { continue };
        let entry = (user.to_owned(), vm.to_owned());
        if !found.contains(&entry) {
            found.push(entry);
        }
    }
    found
}

/// Counts the slots `GridOps`'s VMs hold and names every other running VM:
/// `tart run` processes (any user, any Tart home) and VMs this agent's Tart
/// home lists as running, that are not one of this agent's runners.
/// `processes` is `None` when the process list could not be read.
fn vm_slot_usage(
    records: &HashMap<String, TartRecord>,
    vms: &HashMap<String, String>,
    processes: Option<&[(String, String)]>,
) -> VmSlotUsage {
    let own = records
        .values()
        .filter(|record| !record.is_native())
        .map(|record| record.vm_name.as_str())
        .collect::<std::collections::HashSet<_>>();
    let gridops = own
        .iter()
        .filter(|vm| vms.get(**vm).is_some_and(|state| state == "running"))
        .count();
    let mut runner_ids = records
        .values()
        .filter(|record| {
            !record.is_native()
                && vms
                    .get(&record.vm_name)
                    .is_some_and(|state| state == "running")
        })
        .map(|record| record.runner_id.clone())
        .collect::<Vec<_>>();
    runner_ids.sort();
    runner_ids.dedup();
    let mut external = processes
        .unwrap_or_default()
        .iter()
        .filter(|(_, vm)| !own.contains(vm.as_str()))
        .map(|(user, vm)| ExternalVm {
            name: vm.clone(),
            user: Some(user.clone()),
            source: "tart-process",
        })
        .collect::<Vec<_>>();
    for (name, state) in vms {
        if state == "running"
            && !own.contains(name.as_str())
            && !external.iter().any(|vm| &vm.name == name)
        {
            external.push(ExternalVm {
                name: name.clone(),
                user: None,
                source: "tart-list",
            });
        }
    }
    external.sort_by(|left, right| (&left.name, &left.user).cmp(&(&right.name, &right.user)));
    VmSlotUsage {
        gridops,
        runner_ids,
        external,
        detection: if processes.is_some() {
            "processes"
        } else {
            "tart-list"
        },
    }
}

/// Every `tart run` process on the Mac, or `None` when `ps` fails, in which
/// case only this agent's Tart home is seen.
async fn tart_run_process_list(state: &AgentState) -> Option<Vec<(String, String)>> {
    let output = Command::new(&state.ps_binary)
        .args(["-axww", "-o", "user=,args="])
        .output()
        .await;
    match output {
        Ok(output) if output.status.success() => {
            Some(tart_run_processes(&String::from_utf8_lossy(&output.stdout)))
        }
        Ok(output) => {
            tracing::warn!(status = %output.status, "could not list processes; VMs of other software outside this Tart home are not counted");
            None
        }
        Err(error) => {
            tracing::warn!(error = ?error, "could not list processes; VMs of other software outside this Tart home are not counted");
            None
        }
    }
}

async fn tart_vms(state: &AgentState) -> Result<HashMap<String, String>, AgentError> {
    let output = state
        .tart
        .command()
        .args(["list", "--source", "local", "--format", "json"])
        .output()
        .await
        .map_err(|error| AgentError::Internal(error.into()))?;
    if !output.status.success() {
        return Err(AgentError::Internal(anyhow::anyhow!(
            "tart list failed: {}",
            String::from_utf8_lossy(&output.stderr)
                .chars()
                .take(1_000)
                .collect::<String>()
        )));
    }
    let vms = serde_json::from_slice::<Vec<TartVm>>(&output.stdout)
        .map_err(|error| AgentError::Internal(error.into()))?;
    Ok(vms.into_iter().map(|vm| (vm.Name, vm.State)).collect())
}

async fn disk_capacity(state: &AgentState) -> Result<DiskCapacity, AgentError> {
    let output = Command::new("/bin/df")
        .args(["-Pk", state.home.to_string_lossy().as_ref()])
        .output()
        .await
        .map_err(|error| AgentError::Internal(error.into()))?;
    if !output.status.success() {
        return Err(AgentError::Internal(anyhow::anyhow!(
            "could not inspect Tart disk capacity"
        )));
    }
    let stdout =
        String::from_utf8(output.stdout).map_err(|error| AgentError::Internal(error.into()))?;
    let row = stdout
        .lines()
        .filter(|line| !line.trim().is_empty())
        .nth(1)
        .ok_or_else(|| AgentError::Internal(anyhow::anyhow!("Tart disk capacity was invalid")))?;
    let columns = row.split_whitespace().collect::<Vec<_>>();
    let total_mb = columns
        .get(1)
        .and_then(|value| value.parse::<u64>().ok())
        .map(|value| value / 1_024)
        .ok_or_else(|| {
            AgentError::Internal(anyhow::anyhow!("Tart total disk capacity was invalid"))
        })?;
    let available_mb = columns
        .get(3)
        .and_then(|value| value.parse::<u64>().ok())
        .map(|value| value / 1_024)
        .ok_or_else(|| {
            AgentError::Internal(anyhow::anyhow!("Tart available disk capacity was invalid"))
        })?;
    Ok(DiskCapacity {
        total_mb,
        available_mb,
        minimum_free_mb: state.limits.min_free_disk_mb,
    })
}

async fn cleanup_vm(state: &AgentState, vm_name: &str) {
    let _ = tart_status(&state.tart, ["stop", vm_name]).await;
    let _ = tart_status(&state.tart, ["delete", vm_name]).await;
}

async fn record(state: &AgentState, id: &str) -> Result<TartRecord, AgentError> {
    if !valid_id(id) {
        return Err(AgentError::BadRequest(
            "Tart runner identifier is invalid.".into(),
        ));
    }
    state
        .records
        .read()
        .await
        .get(id)
        .cloned()
        .ok_or_else(|| AgentError::NotFound("Managed Tart runner was not found.".into()))
}

async fn load_records(home: &FsPath) -> Result<HashMap<String, TartRecord>> {
    let mut records = HashMap::new();
    let mut entries = fs::read_dir(home.join("records")).await?;
    while let Some(entry) = entries.next_entry().await? {
        if entry.path().extension().and_then(|value| value.to_str()) != Some("json") {
            continue;
        }
        let record = serde_json::from_slice::<TartRecord>(&fs::read(entry.path()).await?)?;
        if valid_id(&record.id) {
            records.insert(record.id.clone(), record);
        }
    }
    Ok(records)
}

async fn persist_record(state: &AgentState, record: &TartRecord) -> Result<()> {
    let path = record_path(state, &record.id);
    let temporary = path.with_extension("json.tmp");
    fs::write(&temporary, serde_json::to_vec_pretty(record)?).await?;
    fs::rename(temporary, path).await?;
    Ok(())
}

fn record_path(state: &AgentState, id: &str) -> PathBuf {
    state.home.join("records").join(format!("{id}.json"))
}

fn log_path(state: &AgentState, id: &str) -> PathBuf {
    state.home.join("logs").join(format!("{id}.log"))
}

async fn read_log_tail(path: &FsPath, tail: &str) -> Result<Vec<u8>, AgentError> {
    let bytes = match fs::read(path).await {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(AgentError::Internal(error.into())),
    };
    if tail == "all" {
        return Ok(bytes);
    }
    let lines = tail.parse::<usize>().unwrap_or(500);
    if lines == 0 {
        return Ok(Vec::new());
    }
    let start = bytes
        .iter()
        .enumerate()
        .rev()
        .filter(|(_, byte)| **byte == b'\n')
        .nth(lines)
        .map_or(0, |(index, _)| index + 1);
    Ok(bytes[start..].to_vec())
}

async fn tart_status<const N: usize>(tart: &Tart, args: [&str; N]) -> Result<()> {
    let output = tart.command().args(args).output().await?;
    if !output.status.success() {
        anyhow::bail!(
            "Tart command failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
                .chars()
                .take(2_000)
                .collect::<String>()
        );
    }
    Ok(())
}

async fn tart_output<const N: usize>(tart: &Tart, args: [&str; N]) -> Result<String> {
    let output = tart.command().args(args).output().await?;
    if !output.status.success() {
        anyhow::bail!(
            "Tart command failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(String::from_utf8(output.stdout)?)
}

fn valid_name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 96
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn valid_id(value: &str) -> bool {
    value.strip_prefix("tart-").is_some_and(|suffix| {
        suffix.len() == 32 && suffix.bytes().all(|byte| byte.is_ascii_hexdigit())
    })
}

fn valid_guest_path(value: &str) -> bool {
    value.starts_with('/')
        && value.len() <= 512
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'_' | b'.'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn child_path(tart: &str, softnet: Option<&str>, inherited: Option<&str>) -> String {
        tart_child_path(
            FsPath::new(tart),
            softnet.map(FsPath::new),
            inherited.map(std::ffi::OsStr::new),
        )
        .to_string_lossy()
        .into_owned()
    }

    #[test]
    fn tart_child_path_puts_tart_then_softnet_before_the_inherited_path() {
        assert_eq!(
            child_path(
                "/Applications/Tart.app/Contents/MacOS/tart",
                Some("/opt/homebrew/bin/softnet"),
                Some("/usr/bin:/bin:/usr/sbin:/sbin"),
            ),
            "/Applications/Tart.app/Contents/MacOS:/opt/homebrew/bin:/usr/bin:/bin:/usr/sbin:/sbin"
        );
        // Tart and Softnet side by side, the usual Homebrew install.
        assert_eq!(
            child_path(
                "/opt/homebrew/bin/tart",
                Some("/opt/homebrew/bin/softnet"),
                Some("/usr/bin:/bin"),
            ),
            "/opt/homebrew/bin:/usr/bin:/bin"
        );
    }

    #[test]
    fn tart_child_path_falls_back_to_launchds_default_without_an_inherited_path() {
        for inherited in [None, Some(""), Some(":"), Some("::")] {
            assert_eq!(
                child_path("/opt/homebrew/bin/tart", None, inherited),
                "/opt/homebrew/bin:/usr/bin:/bin:/usr/sbin:/sbin",
                "{inherited:?}"
            );
        }
    }

    #[test]
    fn tart_child_path_lists_each_directory_once() {
        // Already on the inherited PATH: moved to the front, not repeated.
        assert_eq!(
            child_path(
                "/opt/homebrew/bin/tart",
                None,
                Some("/usr/bin:/opt/homebrew/bin:/bin")
            ),
            "/opt/homebrew/bin:/usr/bin:/bin"
        );
        // Duplicates in the inherited PATH, spelled alike or not, and empty
        // entries, which would mean the working directory, are dropped.
        assert_eq!(
            child_path(
                "/opt/homebrew/bin/tart",
                Some("/usr/local/bin/softnet"),
                Some("/usr/bin::/usr/local/bin/:/usr/bin:/bin/.:/bin:/opt/homebrew/bin"),
            ),
            "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin/."
        );
    }

    #[test]
    fn tart_child_path_skips_directories_that_cannot_go_on_a_path() {
        // A bare name or a relative path would put a directory relative to the
        // working directory on PATH; a colon cannot be written in PATH at all.
        for tart in ["tart", "bin/tart", "./tart", "/odd:dir/tart", ""] {
            assert_eq!(
                child_path(tart, None, Some("/usr/bin:/bin")),
                "/usr/bin:/bin",
                "{tart:?}"
            );
        }
        assert_eq!(
            child_path("/opt/homebrew/bin/tart", Some("softnet"), Some("/usr/bin")),
            "/opt/homebrew/bin:/usr/bin"
        );
        assert_eq!(
            child_path("/tart", None, Some("/usr/bin")),
            "/:/usr/bin",
            "the root directory is a directory like any other"
        );
        assert_eq!(
            child_path(
                "/Volumes/My Disk/tart & co/tart",
                Some("/Volumes/My Disk/softnet"),
                None,
            ),
            "/Volumes/My Disk/tart & co:/Volumes/My Disk:/usr/bin:/bin:/usr/sbin:/sbin"
        );
    }

    #[test]
    fn find_softnet_returns_the_first_executable_softnet() -> Result<()> {
        use std::os::unix::fs::PermissionsExt as _;
        let root_temp = tempfile::Builder::new()
            .prefix("gridops-softnet-")
            .tempdir()?;
        let root = root_temp.path().to_path_buf();
        let (empty, plain, found, later) = (
            root.join("empty"),
            root.join("plain"),
            root.join("found"),
            root.join("later"),
        );
        for dir in [&empty, &plain, &found, &later] {
            std::fs::create_dir_all(dir)?;
        }
        // Not executable, so not what Tart would run.
        std::fs::write(plain.join("softnet"), "")?;
        for dir in [&found, &later] {
            std::fs::write(dir.join("softnet"), "")?;
            std::fs::set_permissions(dir.join("softnet"), std::fs::Permissions::from_mode(0o755))?;
        }
        // A directory named softnet is not a binary either.
        std::fs::create_dir_all(empty.join("softnet"))?;
        let result = find_softnet([
            PathBuf::from("relative"),
            empty.clone(),
            plain.clone(),
            found.clone(),
            later.clone(),
        ]);
        let none = find_softnet([empty, plain]);
        assert_eq!(result, Some(found.join("softnet")));
        assert_eq!(none, None);
        Ok(())
    }

    #[test]
    fn validates_tart_runtime_identifiers() {
        assert!(valid_id("tart-0123456789abcdef0123456789abcdef"));
        assert!(!valid_id("0123456789abcdef"));
        assert!(valid_name("macos-ci-1234abcd"));
        assert!(!valid_name("macos ci"));
    }

    #[test]
    fn generated_runner_script_keeps_jit_secret_off_command_line() {
        let script = runner_script("/Users/admin/actions-runner");
        assert!(script.contains("read -r GRIDOPS_BOOTSTRAP_SECRET"));
        assert!(script.contains("mkdir -p \"$runner_root/_diag\""));
        assert!(script.contains("_diag/pages/*.log"));
        assert!(!script.contains("fake-jit"));
    }

    #[test]
    fn generated_bitbucket_script_reads_its_one_time_secret_from_stdin() {
        let script = bitbucket_runner_script(
            "/Users/admin/atlassian-bitbucket-pipelines-runner",
            &BitbucketBootstrap {
                account_uuid: "{account}".into(),
                repository_uuid: None,
                runner_uuid: "{runner}".into(),
                oauth_client_id: "client".into(),
            },
        );
        assert!(script.contains("read -r GRIDOPS_BOOTSTRAP_SECRET"));
        assert!(script.contains("--OAuthClientSecret \"$GRIDOPS_BOOTSTRAP_SECRET\""));
        assert!(!script.contains("fake-secret"));
    }

    fn provision_request(runtime: &str, image: &str) -> ProvisionRunner {
        ProvisionRunner {
            runner_id: "runner-1".into(),
            pool_id: "pool-1".into(),
            name: "homelab-abcd1234".into(),
            image: image.into(),
            mode: "ephemeral".into(),
            provider: "tart".into(),
            platform: "github".into(),
            jit_config: Some("j".repeat(64)),
            bitbucket: None,
            bitbucket_oauth_client_secret: None,
            gitlab: None,
            gitlab_runner_token: None,
            cpu_limit: 3.0,
            memory_limit_mb: 6_144,
            runtime: runtime.into(),
        }
    }

    #[test]
    fn native_runners_need_no_image_but_vm_runners_do() {
        assert!(provision_request("native", "").validate().is_ok());
        assert!(provision_request("vm", "").validate().is_err());
        assert!(
            provision_request("vm", "gridops-macos-tahoe-base")
                .validate()
                .is_ok()
        );
        assert!(provision_request("qemu", "").validate().is_err());
    }

    #[test]
    fn native_execution_is_refused_for_bitbucket() {
        let mut request = provision_request("native", "");
        request.platform = "bitbucket".into();
        request.mode = "persistent".into();
        assert!(request.validate().is_err());
    }

    #[test]
    fn runner_script_surfaces_diagnostics_when_no_job_ran() {
        let script = runner_script("/Users/admin/actions-runner");
        // Without this the listener's own failure reason never leaves the guest,
        // which is how a deprecated-runner rejection reads as a silent churn loop.
        assert!(script.contains("without accepting a job"));
        assert!(script.contains("tail -n 40 \"$runner_diagnostics\""));
        // The decision must rest on a page having been forwarded, not on the
        // pages still existing: an ephemeral runner deletes them as it exits, so
        // checking for them would report every successful run as job-less.
        assert!(script.contains(": > \"$forwarded_state/.forwarded\""));
        assert!(script.contains("if [ ! -e \"$forwarded_state/.forwarded\" ]"));
    }

    #[test]
    fn host_capabilities_describe_this_machine() {
        assert!(matches!(host_os_label(), "macOS" | "linux"));
        assert!(matches!(host_arch_label(), "ARM64" | "X64"));
        assert!(matches!(runner_platform_slug(), "osx" | "linux"));
        assert!(matches!(host_runner_arch(), "arm64" | "x64"));
    }

    #[tokio::test]
    async fn tails_complete_lines() -> Result<()> {
        let path_temp = tempfile::Builder::new()
            .prefix("gridops-tart-log-")
            .tempdir()?;
        let path = path_temp.path().join("tart.log");
        fs::write(&path, b"one\ntwo\nthree\n").await?;
        let Ok(tail) = read_log_tail(&path, "2").await else {
            anyhow::bail!("log tail failed")
        };
        assert_eq!(tail, b"two\nthree\n");
        Ok(())
    }

    // ---- Waiting for one of the Mac's two VM slots ----

    #[test]
    fn recognises_the_virtualization_frameworks_vm_limit() {
        assert!(vm_slot_limit_reached(
            "Error: The number of VMs exceeds the system limit."
        ));
        assert!(vm_slot_limit_reached(
            "Error Domain=VZErrorDomain Code=6 \"The number of VMs exceeds the system limit.\""
        ));
        assert!(vm_slot_limit_reached(
            "the number of vms exceeds the system limit"
        ));
        assert!(!vm_slot_limit_reached("Error: the VM is already running"));
        assert!(!vm_slot_limit_reached("disk image is corrupted"));
        assert!(!vm_slot_limit_reached(""));
    }

    #[test]
    fn slot_wait_backs_off_from_seconds_to_half_a_minute() {
        let wait = VmSlotWait::from_seconds(600);
        let delays = (0..7).map(|retry| wait.delay(retry)).collect::<Vec<_>>();
        assert_eq!(
            delays,
            [2, 4, 8, 16, 30, 30, 30].map(Duration::from_secs).to_vec()
        );
        assert_eq!(wait.max_wait, Duration::from_mins(10));
    }

    #[test]
    fn the_no_slot_message_names_the_limit_and_other_software() {
        assert_eq!(
            NoVmSlot {
                waited_seconds: 600
            }
            .to_string(),
            "no macOS VM slot became free within 600 seconds; the Mac allows two VMs at once, including VMs of other software"
        );
    }

    #[test]
    fn the_whole_start_fits_inside_the_managers_limit() {
        // The longest slot wait, then a full guest boot after the last
        // `tart run`, then starting the runner, all before the manager stops
        // listening.
        assert_eq!(MAX_VM_SLOT_WAIT_SECONDS, 600);
        assert!(
            Duration::from_secs(MAX_VM_SLOT_WAIT_SECONDS) + GUEST_BOOT_TIMEOUT + START_ALLOWANCE
                <= MANAGER_TART_START_TIMEOUT
        );
        const { assert!(DEFAULT_VM_SLOT_WAIT_SECONDS <= MAX_VM_SLOT_WAIT_SECONDS) };
    }

    #[test]
    fn the_managers_limit_is_the_one_the_manager_uses() {
        // The manager and this agent are built separately, so each names the
        // limit; this keeps them the same.
        let manager = include_str!("../../gridops-manager/src/main.rs");
        let expected = format!(
            "const TART_PROVISION_TIMEOUT: Duration = Duration::from_mins({});",
            MANAGER_TART_START_TIMEOUT.as_secs() / 60
        );
        assert!(
            manager.contains(&expected),
            "the manager no longer has {expected}"
        );
    }

    #[test]
    fn the_installer_refuses_the_same_waits_as_the_agent() {
        let installer = include_str!("../../../scripts/install-tart-agent.sh");
        assert!(installer.contains(&format!(
            "vm_slot_wait=\"${{GRIDOPS_TART_VM_SLOT_WAIT_SECONDS:-{DEFAULT_VM_SLOT_WAIT_SECONDS}}}\""
        )));
        assert!(installer.contains(&format!("(( vm_slot_wait > {MAX_VM_SLOT_WAIT_SECONDS} ))")));
    }

    #[test]
    fn the_defaults_are_two_runners_and_a_sixty_second_slot_wait() {
        // macOS runs two VMs at once and the manager arbitrates them (#98),
        // so the agent's own cap no longer has to hold GridOps to one; the
        // fair queue does the waiting, so the agent's wait is a short safety
        // net.
        assert_eq!(DEFAULT_MAX_RUNNERS, 2);
        assert_eq!(DEFAULT_VM_SLOT_WAIT_SECONDS, 60);
        let installer = include_str!("../../../scripts/install-tart-agent.sh");
        assert!(installer.contains(&format!(
            "max_runners=\"${{GRIDOPS_TART_MAX_RUNNERS:-{DEFAULT_MAX_RUNNERS}}}\""
        )));
        // Where the defaults are written down for operators.
        for (name, text) in [
            (".env.example", include_str!("../../../.env.example")),
            (
                "docs/macos-runners.md",
                include_str!("../../../docs/macos-runners.md"),
            ),
        ] {
            assert!(
                text.contains(&format!(
                    "\nGRIDOPS_TART_MAX_RUNNERS={DEFAULT_MAX_RUNNERS}\n"
                )),
                "{name} states another GRIDOPS_TART_MAX_RUNNERS default"
            );
            assert!(
                text.contains(&format!(
                    "\nGRIDOPS_TART_VM_SLOT_WAIT_SECONDS={DEFAULT_VM_SLOT_WAIT_SECONDS}\n"
                )),
                "{name} states another GRIDOPS_TART_VM_SLOT_WAIT_SECONDS default"
            );
        }
    }

    #[test]
    fn a_slot_wait_that_cannot_fit_is_refused_with_the_reason() -> Result<()> {
        for seconds in [0, 180, 600] {
            assert_eq!(
                vm_slot_wait_setting(seconds)?.max_wait,
                Duration::from_secs(seconds)
            );
        }
        for seconds in [601, 1_800] {
            let Err(error) = vm_slot_wait_setting(seconds) else {
                anyhow::bail!("{seconds} seconds should be refused");
            };
            assert_eq!(
                error.to_string(),
                format!(
                    "GRIDOPS_TART_VM_SLOT_WAIT_SECONDS is {seconds}, but at most 600 fits: the runner manager waits 900 seconds for a Tart runner start, and after the wait the agent needs up to 300 seconds to boot the VM and start the runner. Set it from 0 to 600."
                )
            );
        }
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn the_wait_counts_from_the_start_request_not_from_the_clone() -> Result<()> {
        let (calls, attempt) = busy_then_booted(usize::MAX);
        let request_started = tokio::time::Instant::now();
        // Cloning the VM took the first minute of a three-minute wait.
        tokio::time::advance(Duration::from_mins(1)).await;
        let result = boot_when_slot_free(
            VmSlotWait::from_seconds(180),
            request_started,
            attempt,
            |_| {},
        )
        .await;
        let Err(BootError::NoSlot(no_slot)) = result else {
            anyhow::bail!("expected a no-slot failure, got {result:?}")
        };
        assert_eq!(no_slot.waited_seconds, 180);
        assert_eq!(request_started.elapsed(), Duration::from_mins(3));
        assert!(count(&calls) > 1);
        Ok(())
    }

    /// Attempts that find the slot busy `busy` times, then boot, counting calls.
    fn busy_then_booted(
        busy: usize,
    ) -> (
        Arc<std::sync::atomic::AtomicUsize>,
        impl FnMut() -> std::future::Ready<BootOutcome>,
    ) {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = Arc::clone(&calls);
        (calls, move || {
            let call = counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            std::future::ready(if call < busy {
                BootOutcome::SlotBusy
            } else {
                BootOutcome::Booted
            })
        })
    }

    fn count(calls: &std::sync::atomic::AtomicUsize) -> usize {
        calls.load(std::sync::atomic::Ordering::SeqCst)
    }

    #[tokio::test(start_paused = true)]
    async fn a_busy_slot_is_waited_for_and_the_vm_boots_when_it_frees() -> Result<()> {
        let (calls, attempt) = busy_then_booted(3);
        let started = tokio::time::Instant::now();
        let mut waits = Vec::new();
        let result =
            boot_when_slot_free(VmSlotWait::from_seconds(600), started, attempt, |waited| {
                waits.push(waited);
            })
            .await;
        let Ok(()) = result else {
            anyhow::bail!("expected the VM to boot, got {result:?}")
        };
        assert_eq!(count(&calls), 4);
        // 2 + 4 + 8 seconds of backoff before the fourth attempt.
        assert_eq!(started.elapsed(), Duration::from_secs(14));
        // Each wait reports how long the runner has been waiting so far.
        assert_eq!(waits, [0, 2, 6].map(Duration::from_secs).to_vec());
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn a_slot_that_stays_busy_fails_after_the_maximum_wait() -> Result<()> {
        let (calls, attempt) = busy_then_booted(usize::MAX);
        let started = tokio::time::Instant::now();
        let result =
            boot_when_slot_free(VmSlotWait::from_seconds(600), started, attempt, |_| {}).await;
        let Err(BootError::NoSlot(no_slot)) = result else {
            anyhow::bail!("expected a no-slot failure, got {result:?}")
        };
        assert_eq!(no_slot.waited_seconds, 600);
        // Never waits past the maximum: the last retry lands on it exactly.
        assert_eq!(started.elapsed(), Duration::from_mins(10));
        // 2+4+8+16 = 30 s, then 30 s steps up to 600 s: 4 + 19 retries after the first try.
        assert_eq!(count(&calls), 24);
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn an_unrelated_start_failure_is_not_waited_for() -> Result<()> {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = Arc::clone(&calls);
        let started = tokio::time::Instant::now();
        let mut waits = Vec::new();
        let result = boot_when_slot_free(
            VmSlotWait::from_seconds(600),
            started,
            move || {
                counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                std::future::ready(BootOutcome::Failed(anyhow::anyhow!(
                    "disk image is corrupted"
                )))
            },
            |waited| waits.push(waited),
        )
        .await;
        let Err(BootError::Failed(error)) = result else {
            anyhow::bail!("expected the original failure, got {result:?}")
        };
        assert!(error.to_string().contains("disk image is corrupted"));
        assert_eq!(count(&calls), 1);
        assert!(waits.is_empty());
        assert_eq!(started.elapsed(), Duration::ZERO);
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn a_zero_wait_fails_at_once_with_the_clear_message() -> Result<()> {
        let (calls, attempt) = busy_then_booted(usize::MAX);
        let started = tokio::time::Instant::now();
        let mut waits = Vec::new();
        let result = boot_when_slot_free(VmSlotWait::from_seconds(0), started, attempt, |waited| {
            waits.push(waited);
        })
        .await;
        let Err(BootError::NoSlot(no_slot)) = result else {
            anyhow::bail!("expected a no-slot failure, got {result:?}")
        };
        assert_eq!(
            no_slot.to_string(),
            "no macOS VM slot became free within 0 seconds; the Mac allows two VMs at once, including VMs of other software"
        );
        assert_eq!(count(&calls), 1);
        assert!(waits.is_empty());
        assert_eq!(started.elapsed(), Duration::ZERO);
        Ok(())
    }

    // ---- The same, end to end through the provisioning handler ----
    //
    // A shell script stands in for `tart`, so the handler's real clone, run,
    // wait and cleanup steps run on any Unix machine. It logs each call and
    // answers `tart run` with the Virtualization framework's limit error while
    // `always-busy` exists, or while the `busy` counter is above zero.
    //
    // `always-busy` is the slot a test holds and frees while the agent retries
    // `tart run` (#124): the fake only tests for it and the test alone creates
    // or removes it, so freeing the slot cannot be lost to a retry. The `busy`
    // counter is rewritten by every retry, so it is only for a test that sets
    // it before provisioning and never touches it again.
    //
    // Commands run at once (`tart run` stays up while the agent polls with
    // `tart exec`), and a long line (a PATH, a runner script) is written in
    // more than one piece, so a shared log file mixes them (#124). Each
    // command writes each log entry, its call to `calls/` and its PATH to
    // `paths/`, to a file of its own and renames it into place whole: a reader
    // never sees a mixed or a half-written entry.

    const FAKE_TART: &str = r#"#!/bin/sh
dir=${0%/*}
# log <log> <format> <arguments>: one whole entry in "$dir/<log>/", written
# under a name starting with `.` and renamed into the log in one step. Names
# start with this command's PID, which no other live command has, so no other
# command writes them; a reused PID skips the names an earlier command left.
log() {
  to="$dir/$1"; shift; n=0
  while [ -e "$to/$$-$n" ]; do n=$((n + 1)); done
  printf "$@" > "$to/.$$-$n"
  mv "$to/.$$-$n" "$to/$$-$n"
}
log calls '%s\n' "$*"
log paths '%s\t%s' "$1" "$PATH"
case "$1" in
  run)
    if [ -f "$dir/always-busy" ]; then
      echo 'Error: The number of VMs exceeds the system limit.' >&2; exit 1
    fi
    busy=$(cat "$dir/busy" 2>/dev/null || echo 0)
    if [ "$busy" -gt 0 ]; then
      echo $((busy - 1)) > "$dir/busy"
      echo 'Error: The number of VMs exceeds the system limit.' >&2; exit 1
    fi
    if [ -f "$dir/broken" ]; then
      echo 'Error: disk image is corrupted' >&2; exit 1
    fi
    echo $$ > "$dir/pid"; touch "$dir/running"; exec sleep 30 ;;
  exec)
    [ -f "$dir/running" ] || exit 1
    if [ "$2" = "-i" ]; then
      # The runner start: keep what the agent wrote to stdin, optionally run
      # until the runner is deleted or while `exec-hold` exists, and exit
      # with a scripted status, as `tart exec` returns the guest command's.
      # `killed` ends it by a signal instead, with no status at all.
      cat > "$dir/stdin"
      if [ -f "$dir/exec-until-deleted" ]; then
        while [ ! -f "$dir/deleted" ]; do sleep 0.05; done
        sleep 0.3
      fi
      while [ -f "$dir/exec-hold" ]; do sleep 0.05; done
      status=$(cat "$dir/exec-status" 2>/dev/null || echo 0)
      if [ "$status" = killed ]; then kill -KILL $$; fi
      exit "$status"
    fi
    exit 0 ;;
  stop)
    # What the record files said when the VM was stopped.
    cat "$dir"/home/records/*.json >> "$dir/records-at-stop" 2>/dev/null
    rm -f "$dir/running"
    if [ -f "$dir/pid" ]; then kill "$(cat "$dir/pid")" 2>/dev/null; rm -f "$dir/pid"; fi
    echo stopped >> "$dir/stops-done"
    exit 0 ;;
  clone)
    if [ -f "$dir/slow-clone" ]; then sleep "$(cat "$dir/slow-clone")"; fi
    exit 0 ;;
  delete) touch "$dir/deleted"; exit 0 ;;
  list) cat "$dir/list.json" 2>/dev/null || echo '[]' ;;
  *) exit 0 ;;
esac
"#;

    /// The logs `FAKE_TART` keeps, each a directory of whole entries.
    const LOGS: [&str; 2] = ["calls", "paths"];

    /// Stands in for `ps`: prints `ps-output`, or fails given `ps-broken`.
    const FAKE_PS: &str = r#"#!/bin/sh
dir=$(dirname "$0")
[ -f "$dir/ps-broken" ] && exit 1
cat "$dir/ps-output" 2>/dev/null
exit 0
"#;

    const CLONE: &str = "gridops-homelab-abcd1234";

    /// The guest path `FakeTart` configures for `gitlab-runner`: not the
    /// default, so a script that ignores the setting is caught.
    const FAKE_GITLAB_RUNNER_BINARY: &str = "/opt/gridops-test/bin/gitlab-runner";

    /// Writes an executable script from a short-lived `sh`, so this process
    /// never holds it open for writing. Written here, a child that another
    /// test thread forks at that moment would inherit the open file, and
    /// running the script would then fail with "Text file busy".
    pub(super) async fn install_script(path: &FsPath, contents: &str) -> Result<()> {
        let mut child = Command::new("/bin/sh")
            .args(["-c", r#"cat > "$1" && chmod 755 "$1""#, "sh"])
            .arg(path)
            .stdin(Stdio::piped())
            .spawn()?;
        let mut stdin = child.stdin.take().context("script stdin")?;
        stdin.write_all(contents.as_bytes()).await?;
        drop(stdin);
        anyhow::ensure!(
            child.wait().await?.success(),
            "could not write {}",
            path.display()
        );
        Ok(())
    }

    struct FakeTart {
        dir: PathBuf,
        state: AgentState,
        // Removed by `Drop::drop` once it has stopped the fake's VM process;
        // the guard is the fallback if that removal gives up.
        folder: tempfile::TempDir,
    }

    impl FakeTart {
        async fn new(max_wait: Duration) -> Result<Self> {
            use std::os::unix::fs::PermissionsExt as _;
            let dir_temp = tempfile::Builder::new()
                .prefix("gridops-fake-tart-")
                .tempdir()?;
            let dir = dir_temp.path().to_path_buf();
            let home = dir.join("home");
            for path in ["records", "logs"] {
                fs::create_dir_all(home.join(path)).await?;
            }
            for log in LOGS {
                fs::create_dir(dir.join(log)).await?;
            }
            let binary = dir.join("tart");
            fs::write(&binary, FAKE_TART).await?;
            fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).await?;
            // A process another test forks while the script is being written
            // inherits the write handle until it execs, and running the
            // script meanwhile fails with "Text file busy". Once one run
            // works no such handle is left, so run it until one does.
            let mut tries = 0;
            loop {
                match Command::new(&binary).arg("probe").status().await {
                    Ok(_) => break,
                    Err(error) if error.raw_os_error() == Some(26) && tries < 100 => {
                        tries += 1;
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                    Err(error) => return Err(error.into()),
                }
            }
            // The warm-up run is not a command the agent issued; forget it.
            for log in LOGS {
                let mut entries = fs::read_dir(dir.join(log)).await?;
                while let Some(entry) = entries.next_entry().await? {
                    fs::remove_file(entry.path()).await?;
                }
            }
            let ps = dir.join("ps");
            install_script(&ps, FAKE_PS).await?;
            let state = AgentState {
                token: SecretString::from("t".repeat(32)),
                tart: Tart::new(binary, env::var_os("PATH").as_deref()),
                ps_binary: ps,
                home,
                runner_root: "/Users/admin/actions-runner".into(),
                bitbucket_runner_root: "/Users/admin/atlassian-bitbucket-pipelines-runner".into(),
                gitlab_runner_binary: FAKE_GITLAB_RUNNER_BINARY.into(),
                network_mode: NetworkMode::Nat,
                limits: AgentLimits {
                    cpu_budget: 4.0,
                    memory_budget_mb: 8_192,
                    max_runners: 1,
                    min_free_disk_mb: 0,
                },
                vm_slot_wait: VmSlotWait {
                    max_wait,
                    first_retry: Duration::from_millis(20),
                    max_retry: Duration::from_millis(50),
                },
                slot_waiters: SlotWaiters::default(),
                records: Arc::default(),
                provision_lock: Arc::default(),
                native: Arc::default(),
                release_lock: Arc::default(),
            };
            Ok(Self {
                dir,
                state,
                folder: dir_temp,
            })
        }

        async fn flag(&self, name: &str, contents: &str) -> Result<()> {
            Ok(fs::write(self.dir.join(name), contents).await?)
        }

        /// Removes a flag `flag` set. Removing a file is atomic, so a fake
        /// command that tests for the flag sees it either there or gone.
        async fn clear(&self, name: &str) -> Result<()> {
            Ok(fs::remove_file(self.dir.join(name)).await?)
        }

        /// Holds the Mac's VM slots until `free_slot`: meanwhile `tart run`
        /// answers with the Virtualization framework's limit error, however
        /// often the agent retries it.
        ///
        /// The fake only tests for `always-busy`, so no retry can undo
        /// `free_slot` (#124).
        async fn hold_slot(&self) -> Result<()> {
            self.flag("always-busy", "").await
        }

        /// Frees the slots `hold_slot` held, while the agent may be retrying
        /// `tart run`.
        async fn free_slot(&self) -> Result<()> {
            self.clear("always-busy").await
        }

        /// The entries of one of the fake's `LOGS`, in the order they were
        /// written. Each command renames its entry into the log once it is
        /// written whole; one still being written has a name starting with
        /// `.` and is not an entry yet.
        async fn logged(&self, log: &str) -> Result<Vec<String>> {
            let mut logged = Vec::new();
            let mut entries = fs::read_dir(self.dir.join(log)).await?;
            while let Some(entry) = entries.next_entry().await? {
                if entry.file_name().to_string_lossy().starts_with('.') {
                    continue;
                }
                let written = entry.metadata().await?.modified()?;
                logged.push((written, fs::read_to_string(entry.path()).await?));
            }
            logged.sort();
            Ok(logged.into_iter().map(|(_, entry)| entry).collect())
        }

        async fn calls(&self) -> Vec<String> {
            self.logged("calls")
                .await
                .unwrap_or_default()
                .iter()
                .flat_map(|call| call.lines().map(ToOwned::to_owned))
                .collect()
        }

        /// Each command the fake ran, with the PATH it ran with, in the
        /// order they were logged.
        async fn logged_paths(&self) -> Result<Vec<(String, String)>> {
            self.logged("paths")
                .await?
                .into_iter()
                .map(|line| {
                    let (command, path) = line.split_once('\t').with_context(|| {
                        let start = line.chars().take(80).collect::<String>();
                        format!("no PATH logged ({} bytes): {start:?}", line.len())
                    })?;
                    Ok((command.to_owned(), path.to_owned()))
                })
                .collect()
        }

        async fn calls_to(&self, command: &str) -> usize {
            self.calls()
                .await
                .iter()
                .filter(|call| call.split(' ').next() == Some(command))
                .count()
        }

        async fn provision(&self) -> Result<(StatusCode, Json<Value>), AgentError> {
            provision_runner(
                State(self.state.clone()),
                AgentAuth,
                Json(provision_request("vm", "gridops-macos-tahoe-base")),
            )
            .await
        }

        /// Whether the agent has let go of the runner: no record, in memory or
        /// on disk, no waiting entry, and the clone deleted.
        async fn released(&self) -> Result<bool> {
            let mut files = fs::read_dir(self.state.home.join("records")).await?;
            Ok(self.state.records.read().await.is_empty()
                && files.next_entry().await?.is_none()
                && self.state.slot_waiters.is_empty()
                && self.calls().await.contains(&format!("delete {CLONE}")))
        }
    }

    impl Drop for FakeTart {
        fn drop(&mut self) {
            if let Ok(pid) = std::fs::read_to_string(self.dir.join("pid")) {
                let _ = std::process::Command::new("kill").arg(pid.trim()).status();
            }
            // Fake commands the agent started may still be running and adding
            // log entries, and a removal that races one fails with the folder
            // not empty. Once the folder is gone they cannot recreate it, so
            // retry until it is (#370).
            for _ in 0..100 {
                match std::fs::remove_dir_all(self.folder.path()) {
                    Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    _ => break,
                }
            }
        }
    }

    /// Tart finds `softnet` on its own PATH, and launchd gives an agent with
    /// no PATH of its own only the system directories, so every Tart command
    /// must be given a PATH that starts with Tart's directory.
    #[tokio::test]
    async fn every_tart_command_gets_a_path_starting_with_tarts_directory() -> Result<()> {
        let tart = FakeTart::new(Duration::from_secs(30)).await?;
        let result = tart.provision().await;
        let Ok((StatusCode::CREATED, _)) = result else {
            anyhow::bail!("expected the runner to start, got {result:?}")
        };
        tart_output(&tart.state.tart, ["--version"]).await?;
        tart_vms(&tart.state)
            .await
            .map_err(|error| anyhow::anyhow!("{error:?}"))?;
        cleanup_vm(&tart.state, CLONE).await;
        // The runner's own stop runs in the background once its exec ends;
        // a stop has logged its PATH by the time it is done.
        wait_for_stops(&tart, 2).await?;

        let paths = tart.logged_paths().await?;
        let mut commands = std::collections::BTreeSet::new();
        let inherited = env::var_os("PATH").unwrap_or_default();
        for (command, path) in &paths {
            commands.insert(command.clone());
            let entries = env::split_paths(path).collect::<Vec<_>>();
            assert_eq!(
                entries.first().map(PathBuf::as_path),
                Some(tart.dir.as_path()),
                "{command}: {path}"
            );
            for entry in env::split_paths(&inherited).filter(|entry| entry.is_absolute()) {
                assert!(entries.contains(&entry), "{command} lost {entry:?}: {path}");
            }
        }
        for command in [
            "--version",
            "clone",
            "set",
            "run",
            "exec",
            "list",
            "stop",
            "delete",
        ] {
            assert!(commands.contains(command), "{command} never ran: {paths:?}");
        }
        Ok(())
    }

    /// The agent runs Tart commands at once (`tart run` stays up while it
    /// polls with `tart exec`), and the test above reads every PATH the fake
    /// logged. Two commands logging at the same moment must not mix their
    /// entries (#124): a PATH the shell writes in more than one piece did,
    /// in 7 of 300 runs of the test above on a loaded machine.
    #[tokio::test]
    async fn tart_commands_run_at_once_each_log_their_whole_path() -> Result<()> {
        const AT_ONCE: usize = 8;
        const ROUNDS: usize = 25;
        let tart = FakeTart::new(Duration::from_secs(30)).await?;
        // A long PATH, so a log line the shell writes in pieces has many.
        let mut entries = (0..600)
            .map(|index| PathBuf::from(format!("/gridops-test/{index:04}/{}", "x".repeat(40))))
            .collect::<Vec<_>>();
        entries.extend(env::split_paths(&env::var_os("PATH").unwrap_or_default()));
        let path = env::join_paths(entries)?
            .into_string()
            .map_err(|path| anyhow::anyhow!("PATH is not UTF-8: {path:?}"))?;
        for _ in 0..ROUNDS {
            let runs = (0..AT_ONCE).map(|_| {
                Command::new(tart.dir.join("tart"))
                    .arg("list")
                    .env("PATH", &path)
                    .stdout(Stdio::null())
                    .status()
            });
            for status in futures_util::future::join_all(runs).await {
                anyhow::ensure!(status?.success(), "tart list failed");
            }
        }
        let logged = tart.logged_paths().await?;
        assert_eq!(logged.len(), AT_ONCE * ROUNDS, "one entry per command");
        for (command, logged_path) in &logged {
            assert_eq!(command, "list");
            assert!(
                logged_path == &path,
                "a mixed entry of {} bytes, not {}",
                logged_path.len(),
                path.len()
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn provisioning_waits_out_a_busy_slot_and_starts_the_runner() -> Result<()> {
        let tart = FakeTart::new(Duration::from_secs(30)).await?;
        tart.flag("busy", "2").await?;
        let result = tart.provision().await;
        let Ok((status, Json(body))) = result else {
            anyhow::bail!("expected the runner to start, got {result:?}")
        };
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(body["state"], "running");
        assert_eq!(tart.calls_to("run").await, 3, "{:?}", tart.calls().await);
        // The clone is kept across the retries: cloned once, never deleted.
        assert_eq!(tart.calls_to("clone").await, 1);
        assert_eq!(tart.calls_to("delete").await, 0);
        assert_eq!(tart.state.records.read().await.len(), 1);
        assert!(tart.state.slot_waiters.is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn provisioning_gives_up_after_the_maximum_wait_and_removes_the_clone() -> Result<()> {
        let tart = FakeTart::new(Duration::from_millis(300)).await?;
        tart.flag("always-busy", "").await?;
        let result = tart.provision().await;
        let Err(AgentError::Unavailable { code, message }) = result else {
            anyhow::bail!("expected the no-slot failure, got {result:?}")
        };
        assert_eq!(code, "vm_slot_unavailable");
        // The maximum is reported in whole seconds; this test's is 0.3 s.
        assert_eq!(
            message,
            "no macOS VM slot became free within 0 seconds; the Mac allows two VMs at once, including VMs of other software"
        );
        assert!(tart.calls_to("run").await > 2, "it retried while waiting");
        assert!(tart.released().await?, "{:?}", tart.calls().await);
        Ok(())
    }

    #[tokio::test]
    async fn a_slow_clone_uses_up_the_wait_it_counts_towards() -> Result<()> {
        // The wait counts from the start request, so a clone that takes
        // longer than the whole wait leaves one try at `tart run`, no more.
        let tart = FakeTart::new(Duration::from_secs(1)).await?;
        tart.flag("slow-clone", "2").await?;
        tart.flag("always-busy", "").await?;
        let result = tart.provision().await;
        let Err(AgentError::Unavailable { code, .. }) = result else {
            anyhow::bail!("expected the no-slot failure, got {result:?}")
        };
        assert_eq!(code, "vm_slot_unavailable");
        assert_eq!(tart.calls_to("run").await, 1, "{:?}", tart.calls().await);
        assert!(tart.released().await?, "{:?}", tart.calls().await);
        Ok(())
    }

    #[tokio::test]
    async fn provisioning_does_not_wait_on_an_unrelated_run_failure() -> Result<()> {
        let tart = FakeTart::new(Duration::from_secs(30)).await?;
        tart.flag("broken", "").await?;
        let started = std::time::Instant::now();
        let result = tart.provision().await;
        let Err(AgentError::Internal(error)) = result else {
            anyhow::bail!("expected an ordinary start failure, got {result:?}")
        };
        // It fails on tart's own exit, not after the guest agent's three minutes.
        assert!(started.elapsed() < Duration::from_secs(20));
        assert!(
            format!("{error:#}").contains("disk image is corrupted"),
            "{error:#}"
        );
        assert_eq!(tart.calls_to("run").await, 1);
        assert!(tart.released().await?, "{:?}", tart.calls().await);
        Ok(())
    }

    #[tokio::test]
    async fn provisioning_with_waiting_disabled_fails_at_once_with_the_clear_message() -> Result<()>
    {
        let tart = FakeTart::new(Duration::ZERO).await?;
        tart.flag("always-busy", "").await?;
        let result = tart.provision().await;
        let Err(AgentError::Unavailable { message, .. }) = result else {
            anyhow::bail!("expected the no-slot failure, got {result:?}")
        };
        assert!(message.starts_with("no macOS VM slot became free within 0 seconds;"));
        assert_eq!(tart.calls_to("run").await, 1);
        assert!(tart.released().await?, "{:?}", tart.calls().await);
        Ok(())
    }

    #[tokio::test]
    async fn a_runner_waiting_for_a_slot_is_listed_as_waiting() -> Result<()> {
        let tart = FakeTart::new(Duration::from_secs(30)).await?;
        tart.hold_slot().await?;
        let provisioning = tokio::spawn({
            let state = tart.state.clone();
            async move {
                provision_runner(
                    State(state),
                    AgentAuth,
                    Json(provision_request("vm", "gridops-macos-tahoe-base")),
                )
                .await
                .map(|_| ())
            }
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        let runner = loop {
            let Ok(Json(list)) = list_runners(State(tart.state.clone()), AgentAuth).await else {
                anyhow::bail!("listing runners failed")
            };
            if let Some(runner) = list["runners"]
                .as_array()
                .and_then(|runners| runners.first())
                && runner["state"] == "created"
            {
                break runner.clone();
            }
            anyhow::ensure!(
                std::time::Instant::now() < deadline,
                "never listed as waiting"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        assert!(
            runner["status"]
                .as_str()
                .is_some_and(|status| status.starts_with("waiting for a free macOS VM slot")),
            "{runner}"
        );
        // Free the slot: the runner starts and is no longer listed as waiting.
        tart.free_slot().await?;
        let Ok(Ok(())) = provisioning.await else {
            anyhow::bail!("the runner did not start once the slot was free")
        };
        assert!(tart.state.slot_waiters.is_empty());
        Ok(())
    }

    /// The test above frees the slot while the agent retries `tart run`
    /// every 20 to 50 ms (#124). If a retry wrote the state the slot is held
    /// by, a retry that read it just before the test freed the slot would
    /// write it back, and the slot would stay held past the agent's wait.
    /// So `tart run` must only read that state; the test alone changes it.
    #[tokio::test]
    async fn tart_run_never_writes_the_state_a_held_slot_is_kept_in() -> Result<()> {
        // Every top-level file a test may set, as opposed to the scripts and
        // the `calls` and `paths` log directories the fake writes to on every
        // command (directories are skipped below).
        async fn test_state(tart: &FakeTart) -> Result<std::collections::BTreeMap<String, String>> {
            let mut state = std::collections::BTreeMap::new();
            let mut entries = fs::read_dir(&tart.dir).await?;
            while let Some(entry) = entries.next_entry().await? {
                let name = entry.file_name().to_string_lossy().into_owned();
                if entry.file_type().await?.is_file()
                    && !["tart", "ps", "calls", "paths"].contains(&name.as_str())
                {
                    state.insert(name, fs::read_to_string(entry.path()).await?);
                }
            }
            Ok(state)
        }
        async fn run(tart: &FakeTart) -> Result<std::process::Output> {
            Ok(Command::new(tart.dir.join("tart"))
                .args(["run", CLONE])
                .output()
                .await?)
        }

        let tart = FakeTart::new(Duration::from_secs(30)).await?;
        // Once the slot is free, `run` fails on this instead of starting a VM.
        tart.flag("broken", "").await?;
        tart.hold_slot().await?;
        let held = test_state(&tart).await?;
        for _ in 0..2 {
            let output = run(&tart).await?;
            assert!(
                String::from_utf8_lossy(&output.stderr).contains("exceeds the system limit"),
                "the slot is held: {output:?}"
            );
        }
        assert_eq!(
            test_state(&tart).await?,
            held,
            "a retried `tart run` changed the state the test holds the slot with"
        );

        tart.free_slot().await?;
        let output = run(&tart).await?;
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("disk image is corrupted"),
            "the slot is free: {output:?}"
        );
        Ok(())
    }

    // ---- Who holds the Mac's VM slots (#95) ----
    //
    // The control plane owns the slot budget; the agent says how many slots
    // GridOps' own VMs hold and which VMs other software runs.

    const PS_OUTPUT: &str = "\
admin     /opt/homebrew/Cellar/tart/2.30.0/tart.app/Contents/MacOS/tart run --no-graphics --no-audio gridops-homelab-abcd1234
ci        /opt/homebrew/Cellar/tart/2.30.0/tart.app/Contents/MacOS/tart run --no-graphics --dir src:/tmp/x runner-warm-1
ci        /bin/sh -c tart run runner-warm-1
ci        /Applications/My Tools/tart run --net-softnet runner-warm-2
admin     /usr/bin/vim /tmp/tart run.txt
admin     /opt/homebrew/bin/tart list --format json
admin     tart run
";

    fn external(name: &str, user: Option<&str>, source: &'static str) -> ExternalVm {
        ExternalVm {
            name: name.into(),
            user: user.map(ToOwned::to_owned),
            source,
        }
    }

    #[test]
    fn finds_tart_run_processes_of_any_user_and_names_their_vms() {
        assert_eq!(
            tart_run_processes(PS_OUTPUT),
            vec![
                ("admin".to_owned(), "gridops-homelab-abcd1234".to_owned()),
                ("ci".to_owned(), "runner-warm-1".to_owned()),
                ("ci".to_owned(), "runner-warm-2".to_owned()),
            ]
        );
        assert!(tart_run_processes("").is_empty());
    }

    fn vm_record(id: &str, vm_name: &str, runtime: &str) -> TartRecord {
        TartRecord {
            id: id.into(),
            runner_id: format!("runner-{id}"),
            pool_id: "pool-1".into(),
            name: vm_name.trim_start_matches("gridops-").into(),
            vm_name: vm_name.into(),
            image: "gridops-macos-tahoe-base".into(),
            cpu_limit: 3.0,
            memory_limit_mb: 6_144,
            created_at: "2026-11-03T00:00:00.000Z".into(),
            runtime: runtime.into(),
            root: None,
            platform: None,
            exit_code: None,
        }
    }

    #[test]
    fn slot_usage_counts_gridops_vms_and_names_every_other_running_vm() {
        let records = HashMap::from([
            (
                "tart-1".to_owned(),
                vm_record("tart-1", "gridops-homelab-abcd1234", "vm"),
            ),
            // Cloned and waiting for a slot: holds none.
            (
                "tart-2".to_owned(),
                vm_record("tart-2", "gridops-homelab-waiting1", "vm"),
            ),
            ("tart-3".to_owned(), vm_record("tart-3", "", "native")),
        ]);
        let vms = HashMap::from([
            ("gridops-homelab-abcd1234".to_owned(), "running".to_owned()),
            ("gridops-homelab-waiting1".to_owned(), "stopped".to_owned()),
            ("runner-warm-3".to_owned(), "running".to_owned()),
            ("runner-warm-2".to_owned(), "running".to_owned()),
            ("gridops-macos-tahoe-base".to_owned(), "stopped".to_owned()),
        ]);
        let usage = vm_slot_usage(&records, &vms, Some(&tart_run_processes(PS_OUTPUT)));
        assert_eq!(usage.gridops, 1);
        // Which runners those are, so the manager stops counting a start's
        // admission once its VM runs and counts the VM once (#101).
        assert_eq!(usage.runner_ids, ["runner-tart-1"]);
        assert_eq!(
            usage.external,
            vec![
                external("runner-warm-1", Some("ci"), "tart-process"),
                external("runner-warm-2", Some("ci"), "tart-process"),
                external("runner-warm-3", None, "tart-list"),
            ]
        );
        assert_eq!(usage.detection, "processes");

        // Without a process list only this Tart home's running VMs are seen.
        let usage = vm_slot_usage(&records, &vms, None);
        assert_eq!(usage.gridops, 1);
        assert_eq!(
            usage.external,
            vec![
                external("runner-warm-2", None, "tart-list"),
                external("runner-warm-3", None, "tart-list"),
            ]
        );
        assert_eq!(usage.detection, "tart-list");
    }

    #[tokio::test]
    async fn health_reports_the_slots_gridops_holds_and_the_vms_of_other_software() -> Result<()> {
        let tart = FakeTart::new(Duration::from_secs(30)).await?;
        tart.flag(
            "list.json",
            r#"[{"Name":"runner-warm-3","State":"running"},{"Name":"gridops-macos-tahoe-base","State":"stopped"}]"#,
        )
        .await?;
        tart.flag(
            "ps-output",
            "ci  /opt/homebrew/bin/tart run --no-graphics runner-warm-1\n",
        )
        .await?;
        let Ok(Json(report)) = health(State(tart.state.clone()), AgentAuth).await else {
            anyhow::bail!("health failed")
        };
        let slots = &report["capacity"]["vmSlots"];
        assert_eq!(slots["gridops"], 0, "{report}");
        assert_eq!(slots["runnerIds"], json!([]), "{report}");
        assert_eq!(
            slots["external"],
            json!([
                {"name": "runner-warm-1", "user": "ci", "source": "tart-process"},
                {"name": "runner-warm-3", "user": null, "source": "tart-list"},
            ])
        );
        assert_eq!(slots["detection"], "processes");

        // A process list that cannot be read still reports what Tart lists.
        tart.flag("ps-broken", "").await?;
        let Ok(Json(report)) = health(State(tart.state.clone()), AgentAuth).await else {
            anyhow::bail!("health failed")
        };
        let slots = &report["capacity"]["vmSlots"];
        assert_eq!(
            slots["external"],
            json!([{"name": "runner-warm-3", "user": null, "source": "tart-list"}])
        );
        assert_eq!(slots["detection"], "tart-list");
        Ok(())
    }

    /// A `POST /v1/runners` body for a GitLab runner, as the manager forwards
    /// it (#137 R2-1).
    pub(super) fn gitlab_request() -> serde_json::Value {
        serde_json::json!({
            "runnerId": "runner-1",
            "poolId": "pool-1",
            "name": "homelab-abcd1234",
            "image": "gridops-macos-tahoe-base",
            "mode": "ephemeral",
            "provider": "tart",
            "platform": "gitlab",
            "runtime": "vm",
            "cpuLimit": 3.0,
            "memoryLimitMb": 6_144,
            "gitlab": {"url": "https://gitlab.example.com", "waitTimeoutSeconds": 600},
            "gitlabRunnerToken": "glrt-tart-request-token-0001",
        })
    }

    #[test]
    fn a_gitlab_request_carries_its_bootstrap_and_token() -> Result<()> {
        let input: ProvisionRunner = serde_json::from_value(gitlab_request())?;
        assert_eq!(
            input
                .gitlab
                .as_ref()
                .map(|gitlab| (gitlab.url.as_str(), gitlab.wait_timeout_seconds)),
            Some(("https://gitlab.example.com", 600))
        );
        assert_eq!(
            input.gitlab_runner_token.as_deref(),
            Some("glrt-tart-request-token-0001")
        );
        let mut github = gitlab_request();
        if let Some(object) = github.as_object_mut() {
            object.remove("gitlab");
            object.remove("gitlabRunnerToken");
            object.insert("platform".into(), "github".into());
        }
        let github: ProvisionRunner = serde_json::from_value(github)?;
        assert!(github.gitlab.is_none() && github.gitlab_runner_token.is_none());
        Ok(())
    }

    /// This crate's copy of `gridops_core::provisioning::GITLAB_EXIT_REASONS`,
    /// pinned by the same literals as the core test.
    #[test]
    fn gitlab_exit_reasons_match_the_core_table() {
        assert_eq!(
            GITLAB_EXIT_REASONS.as_slice(),
            [
                (0, "completed"),
                (75, "idle_expired"),
                (77, "registration_refused"),
                (78, "runner_missing"),
            ]
            .as_slice()
        );
    }

    // ---- GitLab runners on Tart (#142): start, exit code, listing ----
    //
    // `FakeTart` answers the runner's `tart exec -i` with the status in
    // `exec-status`, as `tart exec` returns the guest script's, keeps what the
    // agent wrote to its stdin, and appends the record files to
    // `records-at-stop` whenever a VM is stopped.

    /// A token no command line, error or listing may ever contain.
    const GITLAB_TOKEN: &str = "glrt-tart-e2e-token-must-never-leak";

    fn gitlab_input() -> Result<ProvisionRunner> {
        let mut input: ProvisionRunner = serde_json::from_value(gitlab_request())?;
        input.gitlab_runner_token = Some(GITLAB_TOKEN.into());
        Ok(input)
    }

    async fn start(tart: &FakeTart, input: ProvisionRunner) -> Result<String> {
        let result = provision_runner(State(tart.state.clone()), AgentAuth, Json(input)).await;
        let Ok((StatusCode::CREATED, Json(body))) = result else {
            anyhow::bail!("expected the runner to start, got {result:?}")
        };
        body["id"]
            .as_str()
            .map(ToOwned::to_owned)
            .context("no runner id")
    }

    /// Waits until `tart stop` has finished `count` times. The runner's own
    /// stop runs in the background once its `tart exec` has ended.
    async fn wait_for_stops(tart: &FakeTart, count: usize) -> Result<()> {
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while fs::read_to_string(tart.dir.join("stops-done"))
            .await
            .unwrap_or_default()
            .lines()
            .count()
            < count
        {
            anyhow::ensure!(
                std::time::Instant::now() < deadline,
                "the runner was not stopped: {:?}",
                tart.calls().await
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Ok(())
    }

    async fn listed(state: &AgentState) -> Result<Vec<Value>> {
        let Ok(Json(list)) = list_runners(State(state.clone()), AgentAuth).await else {
            anyhow::bail!("listing runners failed")
        };
        list["runners"]
            .as_array()
            .cloned()
            .context("the listing has no runners array")
    }

    fn stopped(vm_names: &[&str]) -> String {
        Value::Array(
            vm_names
                .iter()
                .map(|name| json!({"Name": name, "State": "stopped"}))
                .collect(),
        )
        .to_string()
    }

    /// The token reaches the guest only on `tart exec`'s stdin. The guest
    /// script's exit status is recorded before the VM is stopped, survives an
    /// agent restart, and is listed as `exitReason` when the table knows it.
    /// An exec killed by a signal has no status: nothing is recorded, and in
    /// particular not 0, which would list a killed runner as completed.
    #[tokio::test]
    async fn a_gitlab_runner_gets_its_token_on_stdin_and_lists_its_exit_reason() -> Result<()> {
        // (the fake exec's ending, the recorded exit code, the exitReason)
        for (ending, recorded, reason) in [
            ("77", Some(77), Some("registration_refused")),
            ("0", Some(0), Some("completed")),
            // #173: an image without gitlab-runner.
            ("78", Some(78), Some("runner_missing")),
            ("killed", None, None),
        ] {
            let tart = FakeTart::new(Duration::from_secs(30)).await?;
            tart.flag("exec-status", ending).await?;
            let id = start(&tart, gitlab_input()?).await?;
            wait_for_stops(&tart, 1).await?;

            assert_eq!(
                fs::read_to_string(tart.dir.join("stdin")).await?,
                format!("{GITLAB_TOKEN}\n")
            );
            let calls = tart.calls().await.join("\n");
            assert!(
                !calls.contains(GITLAB_TOKEN),
                "the token was on a tart command line"
            );
            assert!(
                calls.contains(&format!("exec -i {CLONE} /bin/bash -lc ")),
                "{calls}"
            );
            assert!(calls.contains("run-single"), "{calls}");
            assert!(calls.contains(FAKE_GITLAB_RUNNER_BINARY), "{calls}");

            // Written before the stop, so no listing sees the VM exited
            // without the code.
            let at_stop: TartRecord =
                serde_json::from_str(&fs::read_to_string(tart.dir.join("records-at-stop")).await?)?;
            assert_eq!(at_stop.exit_code, recorded, "exec {ending}");

            let reloaded = load_records(&tart.state.home).await?;
            let record = reloaded.get(&id).context("the record was not kept")?;
            assert_eq!(record.exit_code, recorded, "exec {ending}");
            assert_eq!(record.platform.as_deref(), Some("gitlab"));

            tart.flag("list.json", &stopped(&[CLONE])).await?;
            let runners = listed(&tart.state).await?;
            let [runner] = runners.as_slice() else {
                anyhow::bail!("expected one runner, got {runners:?}")
            };
            assert_eq!(runner["state"], "exited", "{runner}");
            assert_eq!(
                runner.get("exitReason").cloned(),
                reason.map(Value::from),
                "exec {ending}: {runner}"
            );
            assert!(!runner.to_string().contains(GITLAB_TOKEN));
        }
        Ok(())
    }

    /// A failed exit-code write must not leave the VM running (A finding 1):
    /// the runner is stopped all the same.
    #[tokio::test]
    async fn a_gitlab_runner_whose_exit_code_cannot_be_written_is_still_stopped() -> Result<()> {
        let tart = FakeTart::new(Duration::from_secs(30)).await?;
        tart.flag("exec-status", "77").await?;
        tart.flag("exec-hold", "").await?;
        let id = start(&tart, gitlab_input()?).await?;
        // The record is written through `<id>.json.tmp`; a directory there
        // makes that write fail, even for root.
        let blocker = record_path(&tart.state, &id).with_extension("json.tmp");
        fs::create_dir(&blocker).await?;
        tart.clear("exec-hold").await?;

        wait_for_stops(&tart, 1).await?;
        let on_disk: TartRecord =
            serde_json::from_str(&fs::read_to_string(record_path(&tart.state, &id)).await?)?;
        assert_eq!(
            on_disk.exit_code, None,
            "the write did not fail, so this test did not exercise the failure"
        );
        Ok(())
    }

    #[tokio::test]
    async fn only_exited_gitlab_runners_with_a_known_code_list_an_exit_reason() -> Result<()> {
        // (name, platform, recorded exit code, Tart state, expected exitReason)
        type Case = (
            &'static str,
            Option<&'static str>,
            Option<i32>,
            &'static str,
            Option<&'static str>,
        );
        let tart = FakeTart::new(Duration::from_secs(30)).await?;
        let cases: [Case; 9] = [
            (
                "gitlab-completed",
                Some("gitlab"),
                Some(0),
                "stopped",
                Some("completed"),
            ),
            (
                "gitlab-idle",
                Some("gitlab"),
                Some(75),
                "stopped",
                Some("idle_expired"),
            ),
            (
                "gitlab-refused",
                Some("gitlab"),
                Some(77),
                "stopped",
                Some("registration_refused"),
            ),
            (
                "gitlab-other-exit",
                Some("gitlab"),
                Some(1),
                "stopped",
                None,
            ),
            ("gitlab-no-code", Some("gitlab"), None, "stopped", None),
            ("gitlab-running", Some("gitlab"), Some(0), "running", None),
            ("github", Some("github"), Some(0), "stopped", None),
            ("bitbucket", Some("bitbucket"), Some(0), "stopped", None),
            ("before-142", None, Some(0), "stopped", None),
        ];
        let mut vms = Vec::new();
        {
            let mut records = tart.state.records.write().await;
            for (name, platform, exit_code, vm_state, _) in cases {
                let mut record = vm_record(name, &format!("gridops-{name}"), "vm");
                record.platform = platform.map(ToOwned::to_owned);
                record.exit_code = exit_code;
                records.insert(name.to_owned(), record);
                vms.push(json!({"Name": format!("gridops-{name}"), "State": vm_state}));
            }
        }
        tart.flag("list.json", &Value::Array(vms).to_string())
            .await?;
        let runners = listed(&tart.state).await?;
        assert_eq!(runners.len(), cases.len());
        for (name, _, _, vm_state, reason) in cases {
            let runner = runners
                .iter()
                .find(|runner| runner["id"] == name)
                .with_context(|| format!("{name} was not listed"))?;
            let expected_state = if vm_state == "running" {
                "running"
            } else {
                "exited"
            };
            assert_eq!(runner["state"], expected_state, "{name}: {runner}");
            assert_eq!(
                runner.get("exitReason").cloned(),
                reason.map(Value::from),
                "{name}: {runner}"
            );
        }
        Ok(())
    }

    /// Guard, green by design before #142: whatever platform value the agent
    /// writes for a GitHub or a Bitbucket runner, neither lists an
    /// `exitReason` once its VM has exited.
    #[tokio::test]
    async fn github_and_bitbucket_runners_never_list_an_exit_reason() -> Result<()> {
        let github = provision_request("vm", "gridops-macos-tahoe-base");
        let mut bitbucket = provision_request("vm", "gridops-macos-tahoe-base");
        bitbucket.platform = "bitbucket".into();
        bitbucket.mode = "persistent".into();
        bitbucket.jit_config = None;
        bitbucket.bitbucket = Some(BitbucketBootstrap {
            account_uuid: "{account}".into(),
            repository_uuid: None,
            runner_uuid: "{runner}".into(),
            oauth_client_id: "client".into(),
        });
        bitbucket.bitbucket_oauth_client_secret = Some("s".repeat(32));
        for input in [github, bitbucket] {
            let platform = input.platform.clone();
            let tart = FakeTart::new(Duration::from_secs(30)).await?;
            let id = start(&tart, input).await?;
            wait_for_stops(&tart, 1).await?;
            tart.flag("list.json", &stopped(&[CLONE])).await?;
            let runners = listed(&tart.state).await?;
            let [runner] = runners.as_slice() else {
                anyhow::bail!("{platform}: expected one runner, got {runners:?}")
            };
            assert_eq!(runner["state"], "exited", "{platform}: {runner}");
            assert!(runner.get("exitReason").is_none(), "{platform}: {runner}");
            assert!(load_records(&tart.state.home).await?.contains_key(&id));
        }
        Ok(())
    }

    #[tokio::test]
    async fn records_keep_their_exit_code_and_records_from_before_142_still_load() -> Result<()> {
        let tart = FakeTart::new(Duration::from_secs(30)).await?;
        // A record as the agent wrote it before #142: no platform, no exit code.
        let old_id = "tart-0123456789abcdef0123456789abcdef";
        fs::write(
            record_path(&tart.state, old_id),
            format!(
                r#"{{"id":"{old_id}","runnerId":"runner-1","poolId":"pool-1","name":"homelab-abcd1234","vmName":"gridops-homelab-abcd1234","image":"gridops-macos-tahoe-base","cpuLimit":3.0,"memoryLimitMb":6144,"createdAt":"2026-11-03T00:00:00.000Z","runtime":"vm","root":null}}"#
            ),
        )
        .await?;
        let gitlab_id = "tart-fedcba9876543210fedcba9876543210";
        let mut gitlab = vm_record(gitlab_id, "gridops-homelab-gitlab01", "vm");
        gitlab.platform = Some("gitlab".into());
        gitlab.exit_code = Some(75);
        persist_record(&tart.state, &gitlab).await?;

        let records = load_records(&tart.state.home).await?;
        assert_eq!(records.len(), 2);
        let old = records.get(old_id).context("the old record did not load")?;
        assert_eq!((old.platform.as_deref(), old.exit_code), (None, None));
        let gitlab = records
            .get(gitlab_id)
            .context("the GitLab record did not load")?;
        assert_eq!(
            (gitlab.platform.as_deref(), gitlab.exit_code),
            (Some("gitlab"), Some(75))
        );
        Ok(())
    }

    /// The exit code is written by the runner's background task, while a
    /// delete may be removing the same record (A finding 1): the task must
    /// update the record only if it is still there, never re-create it.
    #[tokio::test]
    async fn deleting_a_gitlab_runner_as_it_exits_does_not_bring_its_record_back() -> Result<()> {
        let tart = FakeTart::new(Duration::from_secs(30)).await?;
        tart.flag("exec-status", "77").await?;
        // The runner's exec ends only once the VM has been deleted, so the
        // exit code arrives after the delete removed the record.
        tart.flag("exec-until-deleted", "").await?;
        let id = start(&tart, gitlab_input()?).await?;
        let deleted = delete_runner(State(tart.state.clone()), Path(id.clone()), AgentAuth).await;
        assert!(deleted.is_ok(), "{deleted:?}");
        // The delete's stop, then the runner's own, which follows its write.
        wait_for_stops(&tart, 2).await?;
        assert!(tart.state.records.read().await.is_empty());
        let mut files = fs::read_dir(tart.state.home.join("records")).await?;
        let left = files.next_entry().await?.map(|entry| entry.path());
        assert!(
            left.is_none(),
            "a deleted runner's record came back: {left:?}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_failed_gitlab_start_never_reports_its_token() -> Result<()> {
        let tart = FakeTart::new(Duration::from_secs(30)).await?;
        tart.flag("broken", "").await?;
        let result =
            provision_runner(State(tart.state.clone()), AgentAuth, Json(gitlab_input()?)).await;
        let Err(AgentError::Internal(error)) = &result else {
            anyhow::bail!("expected an ordinary start failure, got {result:?}")
        };
        assert!(!format!("{error:?}").contains(GITLAB_TOKEN));
        assert!(!format!("{error:#}").contains(GITLAB_TOKEN));
        assert!(tart.released().await?, "{:?}", tart.calls().await);
        Ok(())
    }
}
