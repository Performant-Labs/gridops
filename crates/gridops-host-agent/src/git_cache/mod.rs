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
//! - Inside the tunnel ([`proxy`]), a protocol v2 `fetch` at `deepen 1`
//!   ([`protocol`]) is answered by the machine's mirror of the repository
//!   ([`store`]), after GitHub has confirmed that the job's own
//!   `Authorization` reads it. A commit the mirror lacks is fetched into it
//!   once, with that same header, however many jobs ask at a time.
//! - Everything else, and anything the cache can't answer, goes to GitHub
//!   unchanged, so a stale or empty cache gives the same result as none.
//! - The agent stores no GitHub credential: a job's header lives in memory
//!   for its request, reaches a `git fetch` only through that child's
//!   environment, and is never logged.
//!
//! Mirrors are tidied hourly and evicted, least recently used first, above
//! the size limit ([`maintenance`]).

mod maintenance;
mod protocol;
mod proxy;
mod store;
mod tls;

use std::{
    convert::Infallible,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::{Context as _, Result};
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

pub use store::mirror_path;

/// Where a runner container finds the cache's CA certificate.
const CONTAINER_CA: &str = "/etc/gridops-git-cache/ca.pem";
/// The CA certificate in the cache's root, the one file a runner is given.
const CA_FILE: &str = "ca.pem";
/// The only upstream in production.
const GITHUB: &str = "https://github.com";
/// The one host a runner may tunnel to.
const GITHUB_HOST: &str = "github.com";
/// A GiB, the unit of `GRIDOPS_AGENT_GIT_CACHE_MAX_GB`.
pub const GIB: u64 = 1 << 30;
/// The size limit without `GRIDOPS_AGENT_GIT_CACHE_MAX_GB`.
pub const DEFAULT_MAX_BYTES: u64 = 20 * GIB;
/// How long a runner has to complete the TLS handshake inside its tunnel.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);

/// Where the cache keeps its files, where it listens and what it talks to.
pub struct Config {
    root: PathBuf,
    listen: SocketAddr,
    max_bytes: u64,
    upstream: String,
    upstream_ca: Option<PathBuf>,
}

impl Config {
    /// `root` holds the CA and the mirrors (`<state dir>/git-cache` in
    /// production; created if missing). `listen` must be an address the
    /// runner containers reach, never `0.0.0.0`; port 0 picks a free port.
    /// The upstream is GitHub, trusted through the system's roots.
    pub fn new(root: PathBuf, listen: SocketAddr) -> Self {
        Self {
            root,
            listen,
            max_bytes: DEFAULT_MAX_BYTES,
            upstream: GITHUB.to_owned(),
            upstream_ca: None,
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
}

/// A running cache, as the Docker runtime needs it.
#[derive(Clone, Debug)]
pub struct Handle {
    listen: SocketAddr,
    ca_file: PathBuf,
    /// Cleared when the listener stops.
    up: Arc<AtomicBool>,
}

impl Handle {
    /// The address the listener is bound to.
    pub fn listen_addr(&self) -> SocketAddr {
        self.listen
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
        [
            "GIT_CONFIG_COUNT=2".to_owned(),
            "GIT_CONFIG_KEY_0=http.https://github.com/.proxy".to_owned(),
            format!("GIT_CONFIG_VALUE_0=http://{}", self.listen),
            "GIT_CONFIG_KEY_1=http.https://github.com/.sslCAInfo".to_owned(),
            format!("GIT_CONFIG_VALUE_1={CONTAINER_CA}"),
        ]
        .into_iter()
        .flat_map(|variable| ["-e".to_owned(), variable])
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
/// maintenance. Fails only when it cannot start at all (the root, the CA, the
/// bind); once started, nothing it meets ends it.
pub async fn start(config: Config) -> Result<Handle> {
    private_dir(&config.root)?;
    let acceptor = tls::acceptor(&config.root)?;
    let store = Arc::new(store::Store::new(
        config.root.clone(),
        config.upstream.clone(),
        config.upstream_ca.clone(),
    ));
    let proxy = Arc::new(proxy::Proxy::new(
        &config.upstream,
        config.upstream_ca.as_deref(),
        Arc::clone(&store),
    )?);
    let listener = TcpListener::bind(config.listen)
        .await
        .with_context(|| format!("the Git cache cannot listen on {}", config.listen))?;
    let listen = listener.local_addr()?;
    let up = Arc::new(AtomicBool::new(true));
    tokio::spawn(accept(listener, acceptor, proxy, Up(Arc::clone(&up))));
    tokio::spawn(maintenance::run(store, config.max_bytes));
    tracing::info!(
        "Git cache listening on {listen} for GitHub runners, its mirrors in {}",
        config.root.display()
    );
    Ok(Handle {
        listen,
        ca_file: config.root.join(CA_FILE),
        up,
    })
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
    io: TokioIo<hyper::upgrade::Upgraded>,
    acceptor: TlsAcceptor,
    proxy: Arc<proxy::Proxy>,
) {
    let stream = match tokio::time::timeout(HANDSHAKE_TIMEOUT, acceptor.accept(io)).await {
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

    use super::backoff;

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
