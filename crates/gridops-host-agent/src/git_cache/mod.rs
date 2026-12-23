//! The per-machine Git cache for ephemeral runners (#297).
//!
//! Opt-in per machine (`GRIDOPS_AGENT_GIT_CACHE_LISTEN`). The agent listens
//! on an address its runner containers reach and gives each GitHub runner
//! git's command-scope configuration ([`Handle::runner_args`]) that sends
//! `https://github.com/` through it, trusting a per-machine CA whose
//! certificate is the only thing mounted. No workflow changes.
//!
//! - The listener accepts only `CONNECT github.com:443`, and terminates TLS
//!   with a `github.com` certificate signed by that CA ([`tls`]).
//! - Inside the tunnel ([`proxy`]), a protocol v2 `fetch` of any shape
//!   `actions/checkout` sends (depth 1, full, `deepen <n>`, unshallow, tags,
//!   pull request commits, filters; [`protocol`]) is answered by the
//!   machine's mirror of the repository ([`store`]), after GitHub has
//!   confirmed that the job's own `Authorization` reads it. A commit the
//!   mirror lacks is fetched into it once, with that same header, however
//!   many jobs ask at a time; a job waits for that at most the request limit
//!   ([`Config::with_request_refresh_limit`]), then goes to GitHub while the
//!   fetch carries on in the background (#323). A mirror is shallow until a fetch needs more
//!   than depth 1, then whole, and refreshed incrementally from then on. A
//!   fetch that needs more than depth 1 is served only from a mirror whose
//!   history a background check has verified since it last changed; one
//!   that fails the check is rebuilt (#315). No mirror writes or reads a
//!   reachability bitmap. The check's copy of the mirror goes on disk, or
//!   in memory up to an amount set for that ([`memory`], #406).
//! - Everything else, and anything the cache can't answer, goes to GitHub
//!   unchanged, so a stale or empty cache gives the same result as none.
//! - The agent stores no GitHub credential: a job's header lives in memory
//!   for its request, reaches a `git fetch` only through that child's
//!   environment, and is never logged. With a GitHub App configured
//!   ([`app_settings`], #327), the warm-up alone also holds, in memory, a
//!   token of the App that may only read contents ([`app`]); it passes it
//!   on the same way, and never to serve a job.
//!
//! A connection to GitHub that is not set up within
//! [`DEFAULT_CONNECT_BOUND`] is given up for a new one ([`connect`], #401).
//!
//! Mirrors are configured at start, tidied hourly and evicted, least
//! recently used first, above the size limit; `git gc` runs on one only when
//! it is due, at a quiet moment ([`maintenance`]). The mirrors
//! jobs used recently are warmed every few minutes, so a job's wait finds
//! little to fetch ([`warm`]): with no credential (public repositories
//! only), or, with the App, with its token.

mod app;
mod connect;
mod maintenance;
mod memory;
mod protocol;
mod proxy;
mod store;
mod tls;
mod warm;

use std::{
    convert::Infallible,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result, bail};
use http_body_util::Full;
use hyper::{
    Method, Request, Response, StatusCode,
    body::{Bytes, Incoming},
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::TokioIo;
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsAcceptor;

pub use app::{App, app_settings};
pub(crate) use store::git;
pub use store::mirror_path;

/// Where a runner container finds the cache's CA certificate.
const CONTAINER_CA: &str = "/etc/gridops-git-cache/ca.pem";
/// The CA certificate in the cache's root, the one file a runner is given.
const CA_FILE: &str = "ca.pem";
/// The only upstream in production.
const GITHUB: &str = "https://github.com";
/// The API the GitHub App's token is minted at in production (#327).
const GITHUB_API: &str = "https://api.github.com";
/// The one host a runner may tunnel to.
const GITHUB_HOST: &str = "github.com";
/// A GiB, the unit of `GRIDOPS_AGENT_GIT_CACHE_MAX_GB`.
pub const GIB: u64 = 1 << 30;
/// A MiB, the unit of `GRIDOPS_AGENT_GIT_CACHE_CHECK_MEMORY_MB`.
const MIB: u64 = 1 << 20;
/// The size limit without `GRIDOPS_AGENT_GIT_CACHE_MAX_GB`.
pub const DEFAULT_MAX_BYTES: u64 = 20 * GIB;
/// The longest a job's fetch waits on its mirror's refresh without
/// `GRIDOPS_AGENT_GIT_CACHE_REFRESH_LIMIT_SECS` (#323).
pub const DEFAULT_REQUEST_REFRESH_LIMIT: Duration = Duration::from_secs(60);
/// How often a mirror a job used recently is warmed without
/// `GRIDOPS_AGENT_GIT_CACHE_WARM_INTERVAL_SECS` (#323).
pub const DEFAULT_WARM_INTERVAL: Duration = Duration::from_mins(3);
/// How long after a job's last use a mirror is warmed without
/// `GRIDOPS_AGENT_GIT_CACHE_WARM_WINDOW_SECS` (#323).
pub const DEFAULT_WARM_WINDOW: Duration = Duration::from_hours(1);
/// How long a runner has to complete the TLS handshake inside its tunnel.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);
/// The wait after the first failed bind; it doubles after each one.
const BIND_FIRST_WAIT: Duration = Duration::from_secs(1);
/// The longest wait between two attempts to bind.
const BIND_MAX_WAIT: Duration = Duration::from_mins(1);
/// Failed binds that are each logged; after them, at most one a minute.
const BIND_WARNINGS: u32 = 5;
/// The least time between two warnings after the first `BIND_WARNINGS`.
const BIND_WARNING_EVERY: Duration = Duration::from_mins(1);

/// How long a refresh's transfer from GitHub may make no progress before
/// `git` gives it up and the waiting fetch is passed through: a transfer
/// stalled on a lossy uplink otherwise holds the job until the connection is
/// reset, which took 30 minutes on the lossy host on 2026-12-10.
pub const DEFAULT_STALL_LIMIT: Duration = Duration::from_secs(60);

/// How long a connection to GitHub may take to be set up, its TCP connect
/// and its whole TLS handshake, before it is given up and a new one is tried
/// (#401). libcurl's own limit is 300 s, five times the request limit.
pub const DEFAULT_CONNECT_BOUND: Duration = Duration::from_secs(10);

/// Where the cache keeps its files, where it listens and what it talks to.
pub struct Config {
    root: PathBuf,
    listen: SocketAddr,
    max_bytes: u64,
    upstream: String,
    upstream_ca: Option<PathBuf>,
    /// The wait after the first failed bind, and the longest.
    bind_backoff: (Duration, Duration),
    /// How long a refresh's transfer from the upstream may make no progress
    /// before `git` gives it up.
    stall_limit: Duration,
    /// How long a connection to the upstream or the App's API may take to be
    /// set up (#401).
    connect_bound: Duration,
    /// The waits before what the cache fetches from GitHub is tried again
    /// (#385).
    retry_waits: Vec<Duration>,
    /// The most of GitHub's answer to a fetch passed through that is held
    /// before it is relayed, so it can be fetched again whole (#385).
    pass_through_buffer: usize,
    /// How many answers to fetches passed through are held at once (#385).
    pass_through_held: usize,
    request_refresh_limit: Duration,
    warm_interval: Duration,
    warm_window: Duration,
    /// The GitHub App the warm-up reads private repositories with (#327).
    app: Option<App>,
    /// Where the App's token is minted.
    app_api: String,
    /// The memory all checks' copies may hold together, in bytes (#406).
    check_memory: u64,
    /// The directory those copies go under.
    check_memory_dir: PathBuf,
    /// Reads the memory the machine has available.
    available_memory: memory::Available,
    /// What every check takes its copy to need, in place of its estimate.
    check_memory_estimate: Option<u64>,
}

impl Config {
    /// `root` holds the CA and the mirrors (`<state dir>/git-cache` in
    /// production; created if missing). `listen` must be an address the
    /// runner containers reach: [`start`] refuses `0.0.0.0` and `::`. Port 0
    /// picks a free port. The upstream is GitHub, trusted through the
    /// system's roots.
    pub fn new(root: PathBuf, listen: SocketAddr) -> Self {
        Self {
            root,
            listen,
            max_bytes: DEFAULT_MAX_BYTES,
            upstream: GITHUB.to_owned(),
            upstream_ca: None,
            bind_backoff: (BIND_FIRST_WAIT, BIND_MAX_WAIT),
            stall_limit: DEFAULT_STALL_LIMIT,
            connect_bound: DEFAULT_CONNECT_BOUND,
            retry_waits: store::RETRY_WAITS.to_vec(),
            pass_through_buffer: proxy::PASS_THROUGH_BUFFER,
            pass_through_held: proxy::PASS_THROUGH_HELD,
            request_refresh_limit: DEFAULT_REQUEST_REFRESH_LIMIT,
            warm_interval: DEFAULT_WARM_INTERVAL,
            warm_window: DEFAULT_WARM_WINDOW,
            app: None,
            app_api: GITHUB_API.to_owned(),
            check_memory: 0,
            check_memory_dir: PathBuf::from(memory::DIR),
            available_memory: Arc::new(memory::available),
            check_memory_estimate: None,
        }
    }

    /// Another upstream than `https://github.com` (a request for
    /// `/<owner>/<repo>/…` goes to `{base_url}/<owner>/<repo>/…`), and, with
    /// `ca_file`, a PEM file of root certificates that replaces the trust
    /// roots of every upstream connection, the refresh's `git fetch`
    /// included. For tests.
    #[must_use]
    pub fn with_upstream(mut self, base_url: impl Into<String>, ca_file: Option<PathBuf>) -> Self {
        let base_url = base_url.into();
        base_url
            .trim_end_matches('/')
            .clone_into(&mut self.upstream);
        self.upstream_ca = ca_file;
        self
    }

    /// Above `max_bytes` of mirrors, the least recently used are removed.
    #[must_use]
    pub fn with_max_bytes(mut self, max_bytes: u64) -> Self {
        self.max_bytes = max_bytes;
        self
    }

    /// Another stall limit than [`DEFAULT_STALL_LIMIT`]: how long a
    /// refresh's transfer from the upstream may run below
    /// [`store::STALL_BYTES_PER_SECOND`] before `git` gives it up. For tests.
    #[must_use]
    pub fn with_stall_limit(mut self, limit: Duration) -> Self {
        self.stall_limit = limit;
        self
    }

    /// Another bound than [`DEFAULT_CONNECT_BOUND`] on setting up a
    /// connection, TCP connect and TLS handshake together, for a refresh's
    /// `git fetch`, the proxy's requests and the App's token (#401). For
    /// tests.
    #[must_use]
    pub fn with_connect_bound(mut self, bound: Duration) -> Self {
        self.connect_bound = bound;
        self
    }

    /// Other waits than 2 s, then 8 s, before a refresh's failed `git fetch`
    /// or a failed fetch passed through to GitHub is tried again (#385):
    /// one attempt more than there are `waits`. For tests.
    #[must_use]
    pub fn with_retry_waits(mut self, waits: Vec<Duration>) -> Self {
        self.retry_waits = waits;
        self
    }

    /// Another bound than 256 MiB on how much of GitHub's answer to a fetch
    /// passed through is held before it is relayed (#385). For tests.
    #[must_use]
    pub fn with_pass_through_buffer(mut self, bytes: usize) -> Self {
        self.pass_through_buffer = bytes;
        self
    }

    /// Another cap than 2 on how many answers to fetches passed through are
    /// held at once (#385); past it they are relayed as they come. For
    /// tests.
    #[must_use]
    pub fn with_pass_through_held(mut self, answers: usize) -> Self {
        self.pass_through_held = answers;
        self
    }

    /// Another wait between attempts to bind than from 1 s, doubling, to
    /// 60 s: from `first`, doubling, to `cap`. For tests.
    #[must_use]
    pub fn with_backoff(mut self, first: Duration, cap: Duration) -> Self {
        self.bind_backoff = (first, cap);
        self
    }

    /// The longest a job's fetch waits on its mirror, for a refresh above
    /// all, before it goes to GitHub (default
    /// [`DEFAULT_REQUEST_REFRESH_LIMIT`]); the refresh carries on in the
    /// background. At most an hour, the longest a refresh may take. Zero: a
    /// fetch the mirror cannot answer at once goes to GitHub at once.
    #[must_use]
    pub fn with_request_refresh_limit(mut self, limit: Duration) -> Self {
        self.request_refresh_limit = limit;
        self
    }

    /// How often a mirror a job used recently is warmed (default
    /// [`DEFAULT_WARM_INTERVAL`]). Zero turns the warm-up off.
    #[must_use]
    pub fn with_warm_interval(mut self, interval: Duration) -> Self {
        self.warm_interval = interval;
        self
    }

    /// How long after a job last used a mirror it is warmed (default
    /// [`DEFAULT_WARM_WINDOW`]). Zero turns the warm-up off.
    #[must_use]
    pub fn with_warm_window(mut self, window: Duration) -> Self {
        self.warm_window = window;
        self
    }

    /// The GitHub App the warm-up reads private repositories with, from
    /// [`app_settings`] (#327). Only the warm-up holds its token, in memory;
    /// a job's own header still decides what the job may read. Without it,
    /// the warm-up uses no credential.
    #[must_use]
    pub fn with_app(mut self, app: App) -> Self {
        self.app = Some(app);
        self
    }

    /// Another API than `https://api.github.com` to mint the App's token at
    /// (`POST {base_url}/app/installations/<id>/access_tokens`), trusted as
    /// the upstream is ([`Config::with_upstream`]). For tests.
    #[must_use]
    pub fn with_app_api(mut self, base_url: impl Into<String>) -> Self {
        self.app_api = base_url.into();
        self
    }

    /// The memory, in bytes, that the copies the checks of the mirrors'
    /// history make may hold, all together (#406). A copy goes on disk
    /// instead when it does not fit, or the machine is short of available
    /// memory. 0, the default, puts every copy on disk.
    #[must_use]
    pub fn with_check_memory(mut self, bytes: u64) -> Self {
        self.check_memory = bytes;
        self
    }

    /// Another directory than `/dev/shm` for the copies in memory; it must
    /// be on a tmpfs, or they go on disk (#406). For tests.
    #[must_use]
    pub fn with_check_memory_dir(mut self, dir: PathBuf) -> Self {
        self.check_memory_dir = dir;
        self
    }

    /// Another reading of the available memory, in bytes, than the
    /// machine's `MemAvailable` and the agent's cgroup limits; `None`: it
    /// cannot be read (#406). For tests.
    #[must_use]
    pub fn with_available_memory(
        mut self,
        read: impl Fn() -> Option<u64> + Send + Sync + 'static,
    ) -> Self {
        self.available_memory = Arc::new(read);
        self
    }

    /// What every check takes its copy to need, in bytes, in place of an
    /// estimate from its mirror's size (#406). For tests.
    #[must_use]
    pub fn with_check_memory_estimate(mut self, bytes: u64) -> Self {
        self.check_memory_estimate = Some(bytes);
        self
    }
}

/// A setting of the Git cache in whole seconds (#323), `name` its name and
/// `value` its value, if it is set: `default` when it is unset or blank, and
/// when it is not a whole number of seconds, which is logged naming the
/// setting. It never stops the agent.
pub fn seconds_setting(name: &str, value: Option<&str>, default: Duration) -> Duration {
    let Some(value) = value.filter(|value| !value.trim().is_empty()) else {
        return default;
    };
    value
        .trim()
        .parse::<u64>()
        .map(Duration::from_secs)
        .unwrap_or_else(|_| {
            tracing::warn!(
                "{name}={value:?} is not a whole number of seconds; using {}",
                default.as_secs()
            );
            default
        })
}

/// The Git cache's setting `name` of an amount of memory in whole MB, in
/// bytes (#406), given its `value`, if it is set: 0, which is off, when it is
/// unset or blank, and when it is not such a number, which is logged naming
/// the setting. It never stops the agent.
pub fn memory_setting(name: &str, value: Option<&str>) -> u64 {
    let Some(value) = value.filter(|value| !value.trim().is_empty()) else {
        return 0;
    };
    value
        .trim()
        .parse::<u64>()
        .ok()
        .and_then(|mb| mb.checked_mul(MIB))
        .unwrap_or_else(|| {
            tracing::warn!("{name}={value:?} is not a whole number of MB; using 0 (off)");
            0
        })
}

/// A running cache, as the Docker runtime needs it.
#[derive(Clone, Debug)]
pub struct Handle {
    /// The configured address.
    listen: SocketAddr,
    /// The address the listener is bound to, once it is.
    bound: Arc<OnceLock<SocketAddr>>,
    ca_file: PathBuf,
    /// Set once the listener is bound, cleared when it stops.
    up: Arc<AtomicBool>,
}

impl Handle {
    /// The address the listener is bound to, or, until it is, the address
    /// it keeps trying to bind.
    pub fn listen_addr(&self) -> SocketAddr {
        self.bound.get().copied().unwrap_or(self.listen)
    }

    /// The CA certificate a job must trust for the cache's `github.com`.
    pub fn ca_file(&self) -> &Path {
        &self.ca_file
    }

    /// Git's command-scope configuration that sends a job's `https://github.com/` through the
    /// listener and trusts the CA certificate at `ca`, where the job sees it: for a runner
    /// container ([`Self::runner_args`]) and for a container job that opts in
    /// ([`crate::container_job`], #391).
    pub fn job_env(&self, ca: &str) -> Vec<(String, String)> {
        [
            ("GIT_CONFIG_COUNT", "2".to_owned()),
            (
                "GIT_CONFIG_KEY_0",
                "http.https://github.com/.proxy".to_owned(),
            ),
            (
                "GIT_CONFIG_VALUE_0",
                format!("http://{}", self.listen_addr()),
            ),
            (
                "GIT_CONFIG_KEY_1",
                "http.https://github.com/.sslCAInfo".to_owned(),
            ),
            ("GIT_CONFIG_VALUE_1", ca.to_owned()),
        ]
        .into_iter()
        .map(|(name, value)| (name.to_owned(), value))
        .collect()
    }

    /// Whether a runner created now can use the cache: the listener is up
    /// and the certificate it would mount is there.
    pub fn is_up(&self) -> bool {
        self.up.load(Ordering::Acquire) && self.ca_file.is_file()
    }

    /// The `docker create` arguments that send a runner's git to the cache:
    /// the git configuration (`-e GIT_CONFIG_*`, scoped to
    /// `https://github.com/`, which the runner passes on to its job steps)
    /// and the CA certificate, read-only. `--mount`, not `-v`: `-v` would
    /// make the daemon create a missing source as a directory.
    pub fn runner_args(&self) -> Vec<String> {
        self.job_env(CONTAINER_CA)
            .into_iter()
            .flat_map(|(name, value)| ["-e".to_owned(), format!("{name}={value}")])
            .chain([
                "--mount".to_owned(),
                format!(
                    "type=bind,source={},target={CONTAINER_CA},readonly",
                    self.ca_file.display()
                ),
            ])
            .collect()
    }
}

/// Starts the cache: its root, its CA, the listener and the hourly
/// maintenance. Fails only when it cannot start at all: an unspecified listen
/// address (`0.0.0.0`, `::`), refused before anything is created, or the
/// root or the CA. A bind that fails is retried in the background for as long
/// as the agent runs ([`backoff`]); until it succeeds, the handle is not up
/// ([`Handle::is_up`]). Before it returns, once the listener is up or being
/// retried, it configures the mirrors an earlier run left (a few git
/// commands each, failures logged). Once started, nothing it meets ends it.
pub async fn start(config: Config) -> Result<Handle> {
    if config.listen.ip().to_canonical().is_unspecified() {
        bail!(
            "the Git cache will not listen on {}: no runner container can reach an unspecified address; set GRIDOPS_AGENT_GIT_CACHE_LISTEN to one they reach, such as 172.17.0.1:7878",
            config.listen
        );
    }
    private_dir(&config.root)?;
    let acceptor = tls::acceptor(&config.root)?;
    let warming = !config.warm_interval.is_zero() && !config.warm_window.is_zero();
    let mut store = store::Store::new(
        config.root.clone(),
        config.upstream.clone(),
        config.upstream_ca.clone(),
        config.stall_limit,
    )
    .with_request_limit(config.request_refresh_limit)
    .with_connect_bound(config.connect_bound)
    .with_retry_waits(config.retry_waits.clone());
    if warming {
        store = store.with_warm_window(config.warm_window);
    }
    let check_memory = memory::CheckMemory::new(
        &config.root,
        config.check_memory,
        config.check_memory_dir,
        config.available_memory,
        config.check_memory_estimate,
    );
    // Whatever the amount is now: a killed agent may have had one.
    check_memory.remove_leftovers();
    if config.check_memory > 0 {
        check_memory.announce();
        store = store.with_check_memory(Arc::new(check_memory));
    }
    let store = Arc::new(store);
    let proxy = Arc::new(
        proxy::Proxy::new(
            &config.upstream,
            config.upstream_ca.as_deref(),
            config.connect_bound,
            Arc::clone(&store),
        )?
        .with_retries(
            config.retry_waits,
            config.pass_through_buffer,
            config.pass_through_held,
            config.stall_limit,
        ),
    );
    if warming {
        // The App's token is the warm-up's alone: no other part of the
        // cache is given it (#327).
        let token = match config.app {
            Some(app) => {
                let token = app::Token::new(
                    app,
                    &config.app_api,
                    config.upstream_ca.as_deref(),
                    config.connect_bound,
                )?;
                tracing::info!(
                    "Git cache: warm-ups read private repositories with a token of {}, held in memory",
                    token.describe()
                );
                Some(Arc::new(token))
            }
            None => None,
        };
        tokio::spawn(warm::run(
            Arc::clone(&store),
            Arc::clone(&proxy),
            token,
            config.warm_interval,
            config.warm_window,
        ));
    } else if config.app.is_some() {
        tracing::info!("Git cache: the warm-up is off, so the GitHub App is not used");
    }
    let handle = Handle {
        listen: config.listen,
        bound: Arc::new(OnceLock::new()),
        ca_file: config.root.join(CA_FILE),
        up: Arc::new(AtomicBool::new(false)),
    };
    let serving = Serving {
        acceptor,
        proxy,
        bound: Arc::clone(&handle.bound),
        up: Arc::clone(&handle.up),
        root: config.root,
    };
    match bind(config.listen).await {
        Ok((listener, bound)) => serving.begin(listener, bound, 0),
        Err(error) => {
            let mut warnings = Warnings::default();
            let (first, cap) = config.bind_backoff;
            warnings.failed(config.listen, &error, backoff(0, first, cap));
            tokio::spawn(keep_binding(
                config.listen,
                config.bind_backoff,
                warnings,
                serving,
            ));
        }
    }
    maintenance::configure_all(&store).await;
    tokio::spawn(maintenance::run(store, config.max_bytes));
    Ok(handle)
}

/// One attempt to bind `listen`: the listener and the address it got.
async fn bind(listen: SocketAddr) -> std::io::Result<(TcpListener, SocketAddr)> {
    let listener = TcpListener::bind(listen).await?;
    let bound = listener.local_addr()?;
    Ok((listener, bound))
}

/// The wait before the next attempt to bind, after `attempt + 1` failed
/// ones: from `first`, doubling, then `cap` for ever.
fn backoff(attempt: u32, first: Duration, cap: Duration) -> Duration {
    1_u32
        .checked_shl(attempt)
        .and_then(|factor| first.checked_mul(factor))
        .map_or(cap, |wait| wait.min(cap))
}

/// Binds `listen` once it can, waiting on [`backoff`] between attempts,
/// for as long as the agent runs; then serves there.
async fn keep_binding(
    listen: SocketAddr,
    (first, cap): (Duration, Duration),
    mut warnings: Warnings,
    serving: Serving,
) {
    let mut attempt: u32 = 0;
    loop {
        tokio::time::sleep(backoff(attempt, first, cap)).await;
        attempt = attempt.saturating_add(1);
        match bind(listen).await {
            Ok((listener, bound)) => {
                serving.begin(listener, bound, warnings.failures);
                return;
            }
            Err(error) => warnings.failed(listen, &error, backoff(attempt, first, cap)),
        }
    }
}

/// The failed binds so far, and when the last was logged: each of the first
/// `BIND_WARNINGS`, then at most one every `BIND_WARNING_EVERY`.
#[derive(Default)]
struct Warnings {
    failures: u32,
    logged: Option<Instant>,
}

impl Warnings {
    fn failed(&mut self, listen: SocketAddr, error: &std::io::Error, wait: Duration) {
        self.failures = self.failures.saturating_add(1);
        let due = self.failures <= BIND_WARNINGS
            || self
                .logged
                .is_none_or(|logged| logged.elapsed() >= BIND_WARNING_EVERY);
        if due {
            self.logged = Some(Instant::now());
            tracing::warn!(
                "Git cache: cannot listen on {listen} ({error}); retrying in {} s",
                wait.as_secs_f64()
            );
        }
    }
}

/// What the listener serves with, once it is bound.
struct Serving {
    acceptor: TlsAcceptor,
    proxy: Arc<proxy::Proxy>,
    bound: Arc<OnceLock<SocketAddr>>,
    up: Arc<AtomicBool>,
    root: PathBuf,
}

impl Serving {
    /// Serves on `listener`, bound to `bound` after `failures` failed
    /// attempts: the handle reports that address and is up from now on.
    fn begin(self, listener: TcpListener, bound: SocketAddr, failures: u32) {
        // Set once, here: the only place the listener is bound.
        let _ = self.bound.set(bound);
        self.up.store(true, Ordering::Release);
        tokio::spawn(accept(listener, self.acceptor, self.proxy, Up(self.up)));
        let root = self.root.display();
        if failures == 0 {
            tracing::info!(
                "Git cache: listening on {bound} for GitHub runners, its mirrors in {root}"
            );
        } else {
            tracing::info!(
                "Git cache: listening on {bound} for GitHub runners after {failures} failed attempt(s), its mirrors in {root}"
            );
        }
    }
}

/// Creates `path` if it is missing, readable by the agent user only.
fn private_dir(path: &Path) -> Result<()> {
    std::fs::create_dir_all(path)
        .with_context(|| format!("cannot create the Git cache at {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Clears the liveness flag when the accept loop ends, however it ends.
struct Up(Arc<AtomicBool>);

impl Drop for Up {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
        tracing::info!("Git cache listener stopped");
    }
}

async fn accept(listener: TcpListener, acceptor: TlsAcceptor, proxy: Arc<proxy::Proxy>, _up: Up) {
    loop {
        match listener.accept().await {
            Ok((stream, _)) => {
                tokio::spawn(client(stream, acceptor.clone(), Arc::clone(&proxy)));
            }
            Err(error) => {
                // Out of file descriptors, say: wait rather than spin.
                tracing::warn!("Git cache: accepting a connection failed: {error}");
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        }
    }
}

/// One runner connection: a proxy that takes `CONNECT github.com:443` only.
async fn client(stream: TcpStream, acceptor: TlsAcceptor, proxy: Arc<proxy::Proxy>) {
    let service = service_fn(move |request| {
        let (acceptor, proxy) = (acceptor.clone(), Arc::clone(&proxy));
        async move { Ok::<_, Infallible>(connect(request, acceptor, proxy)) }
    });
    if let Err(error) = http1::Builder::new()
        .serve_connection(TokioIo::new(stream), service)
        .with_upgrades()
        .await
    {
        tracing::debug!("Git cache: a runner connection ended: {error}");
    }
}

fn connect(
    request: Request<Incoming>,
    acceptor: TlsAcceptor,
    proxy: Arc<proxy::Proxy>,
) -> Response<Full<Bytes>> {
    if request.method() != Method::CONNECT {
        return refusal(StatusCode::METHOD_NOT_ALLOWED);
    }
    let github = request.uri().authority().is_some_and(|authority| {
        authority.host().eq_ignore_ascii_case(GITHUB_HOST) && authority.port_u16() == Some(443)
    });
    if !github {
        tracing::debug!("Git cache: refused a tunnel to {}", request.uri());
        return refusal(StatusCode::FORBIDDEN);
    }
    tokio::spawn(async move {
        match hyper::upgrade::on(request).await {
            Ok(upgraded) => tunnel(TokioIo::new(upgraded), acceptor, proxy).await,
            Err(error) => tracing::debug!("Git cache: a tunnel never opened: {error}"),
        }
    });
    Response::new(Full::default())
}

fn refusal(status: StatusCode) -> Response<Full<Bytes>> {
    let mut response = Response::new(Full::from(
        "The GridOps Git cache only tunnels to github.com:443.\n",
    ));
    *response.status_mut() = status;
    response
}

/// The TLS session inside a tunnel, and the requests in it.
async fn tunnel(
    host_i: TokioIo<hyper::upgrade::Upgraded>,
    acceptor: TlsAcceptor,
    proxy: Arc<proxy::Proxy>,
) {
    let stream = match tokio::time::timeout(HANDSHAKE_TIMEOUT, acceptor.accept(host_i)).await {
        Ok(Ok(stream)) => stream,
        Ok(Err(error)) => {
            tracing::debug!("Git cache: a runner's TLS handshake failed: {error}");
            return;
        }
        Err(_) => {
            tracing::debug!("Git cache: a runner's TLS handshake timed out");
            return;
        }
    };
    let service = service_fn(move |request| {
        let proxy = Arc::clone(&proxy);
        async move { Ok::<_, Infallible>(proxy.route(request).await) }
    });
    if let Err(error) = http1::Builder::new()
        .serve_connection(TokioIo::new(stream), service)
        .await
    {
        tracing::debug!("Git cache: a tunnel ended: {error}");
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{backoff, memory_setting};

    #[test]
    fn memory_for_checks_is_off_unless_the_setting_is_a_whole_number_of_mb() {
        let read = |value| memory_setting("NAME", value);
        assert_eq!(read(Some("1024")), 1 << 30);
        assert_eq!(read(Some(" 1 ")), 1 << 20);
        // Unset, blank, off, not a whole number, and more than fits in bytes.
        for value in [
            None,
            Some(""),
            Some("  "),
            Some("0"),
            Some("-1"),
            Some("1.5"),
            Some("1GB"),
            Some("18446744073709551615"),
        ] {
            assert_eq!(read(value), 0, "{value:?}");
        }
    }

    /// #303 AC2: the wait after each failed bind, `attempt` counting from 0
    /// for the first: from 1 s, doubling, then 60 s for as long as the agent
    /// runs. The same doubling from the values a test injects.
    #[test]
    fn a_failed_bind_is_retried_after_1_2_4_8_16_32_then_60_seconds_for_ever() {
        let (first, cap) = (Duration::from_secs(1), Duration::from_secs(60));
        let waits: Vec<u64> = (0..10)
            .map(|attempt| backoff(attempt, first, cap).as_secs())
            .collect();
        assert_eq!(waits, [1, 2, 4, 8, 16, 32, 60, 60, 60, 60]);
        for attempt in [31, 32, 64, 1_000, u32::MAX] {
            assert_eq!(backoff(attempt, first, cap), cap, "attempt {attempt}");
        }

        let millis = Duration::from_millis;
        let waits: Vec<Duration> = (0..5)
            .map(|attempt| backoff(attempt, millis(10), millis(50)))
            .collect();
        assert_eq!(
            waits,
            [millis(10), millis(20), millis(40), millis(50), millis(50)]
        );
    }
}
