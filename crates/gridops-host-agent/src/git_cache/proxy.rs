//! The requests inside a runner's tunnel to `github.com`.
//!
//! A protocol v2 upload-pack `fetch` of a shape the cache knows
//! ([`protocol`]) is answered from the repository's mirror, once GitHub has
//! confirmed that the job's own `Authorization` reads the repository.
//! Everything else, and anything the mirror cannot answer, is passed to
//! GitHub unchanged.
//!
//! A fetch the mirror does not answer goes to GitHub as the job sent it, and
//! GitHub's answer is held, up to [`PASS_THROUGH_BUFFER`], before it is
//! relayed (#385): an answer cut short on a lossy link, or a 5xx or 429, is
//! asked for again, twice ([`store::RETRY_WAITS`]), and the job gets a whole
//! answer or none. An answer larger than the buffer is relayed as it comes
//! from there on, and can no longer be asked for again. Any other traffic is
//! passed through as it comes.
//!
//! Each fetch the mirror answers is logged once, at info, with its shape and
//! the bytes sent; each fetch passed through is a warning, once, saying why,
//! since the cache should have answered it. An upload-pack that fails on a
//! mirror after it started sending is a warning naming the repository. Ref
//! listings and other traffic are logged at debug.
//!
//! A request that got no connection to GitHub within the bound is asked
//! again on a new one; one GitHub may have got is not ([`connect::retried`],
//! #401).
//!
//! The proxy's client also makes the warm-up's listing of a repository's
//! refs ([`Proxy::list`], #323), with no credential, or with the GitHub
//! App's token the warm-up passes it (#327), which the proxy never keeps.

use std::{
    collections::HashMap,
    io::Read as _,
    path::Path,
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll},
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result};
use http_body_util::{BodyExt as _, Full, Limited, combinators::UnsyncBoxBody};
use hyper::{
    HeaderMap, Method, Request, Response, StatusCode,
    body::{Bytes, Frame, Incoming},
    header::{self, HeaderName, HeaderValue},
    http::request::Parts,
};
use secrecy::{ExposeSecret as _, SecretString};
use sha2::{Digest as _, Sha256};
use tokio::{
    io::AsyncReadExt as _,
    io::AsyncWriteExt as _,
    sync::{OwnedSemaphorePermit, Semaphore, mpsc},
};

use super::{
    connect, protocol,
    store::{self, Mirror, Store, lock},
};

type BoxError = Box<dyn std::error::Error + Send + Sync>;
/// A response body: a short text, GitHub's, or a mirror's pack.
pub(super) type Body = UnsyncBoxBody<Bytes, BoxError>;

/// How long GitHub's yes to a header and a repository is trusted.
const AUTHORIZED_FOR: Duration = Duration::from_mins(5);
/// The largest upload-pack request read to decide whether a mirror answers.
const MAX_REQUEST: usize = 64 << 20;
/// The most of GitHub's answer to a fetch passed through that is held before
/// it is relayed, so a cut-short answer can be asked for again whole (#385).
pub(super) const PASS_THROUGH_BUFFER: usize = 256 << 20;
/// How many answers to fetches passed through are held at once (#385): at
/// most this many times [`PASS_THROUGH_BUFFER`] in memory. Past it, a fetch
/// passed through is relayed as it comes, as before, and cannot be asked
/// for again.
pub(super) const PASS_THROUGH_HELD: usize = 2;
/// The most of a refusal's body relayed.
const MAX_REFUSAL: usize = 64 << 10;
/// The longest the authorization check may take.
const CHECK_TIMEOUT: Duration = Duration::from_secs(60);
/// The longest a warm-up's listing of a repository's refs may take
/// ([`Proxy::list`]): two small requests.
const LIST_TIMEOUT: Duration = Duration::from_secs(60);
/// The largest listing read: a repository's branches, some MiB at most.
const MAX_LISTING: usize = 16 << 20;
/// The user agent of the cache's own requests to GitHub, so they are never
/// taken for a job's.
const CACHE_AGENT: &str = concat!("git/gridops-git-cache-", env!("CARGO_PKG_VERSION"));
const UPLOAD_PACK_REQUEST: &str = "application/x-git-upload-pack-request";
const UPLOAD_PACK_RESULT: &str = "application/x-git-upload-pack-result";
/// Headers that belong to one connection, never passed on.
const HOP_BY_HOP: [&str; 10] = [
    "connection",
    "keep-alive",
    "proxy-connection",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "expect",
];

/// Why a mirror did not answer an upload-pack call.
enum Declined {
    /// Not a fetch (a ref listing, say): GitHub's, nothing to count.
    NotAFetch,
    /// A fetch the mirror did not answer, and why.
    Fetch(String),
}

impl From<protocol::Unservable> for Declined {
    fn from(unservable: protocol::Unservable) -> Self {
        match unservable {
            protocol::Unservable::NotAFetch => Self::NotAFetch,
            protocol::Unservable::Fetch(why) => Self::Fetch(why),
        }
    }
}

impl From<store::NotReady> for Declined {
    fn from(not_ready: store::NotReady) -> Self {
        Self::Fetch(not_ready.to_string())
    }
}

/// Why GitHub gave a warm-up no listing of a repository ([`Proxy::list`]).
pub(super) enum Unlisted {
    /// GitHub refused a request with no credential (401 or 404): the
    /// repository is private, or gone. A 403 is not one: GitHub also answers
    /// 403 to a request over its rate limit, so it is [`Unlisted::Failed`]
    /// and backs off. A refusal of the App's token is not one either
    /// (#327): it backs off as a failure.
    Refused(StatusCode),
    /// Anything else: GitHub unreachable or slow, an answer cut short or
    /// one the cache cannot read.
    Failed(anyhow::Error),
}

/// GitHub's answer to whether a header reads a repository.
enum Authorization {
    Allowed,
    /// A 401, 403 or 404, relayed as GitHub gave it.
    Refused(Response<Body>),
    /// No clear answer: GitHub decides on the request itself.
    Unknown,
}

pub(super) struct Proxy {
    client: reqwest::Client,
    upstream: String,
    store: Arc<Store>,
    /// The waits before a fetch passed through is sent again (#385).
    retry_waits: Vec<Duration>,
    /// See [`PASS_THROUGH_BUFFER`].
    buffer: usize,
    /// How long GitHub's answer to a fetch passed through may send nothing
    /// before it counts as cut short: the refresh's stall limit.
    stall_limit: Duration,
    /// One permit per answer held at once ([`PASS_THROUGH_HELD`]), kept
    /// until the job's copy of it is gone.
    held: Arc<Semaphore>,
    /// The cap [`Proxy::held`] was made with, for the log.
    held_limit: usize,
    /// When GitHub last said yes, by a digest of the header and the
    /// repository, never the header itself.
    authorized: Mutex<HashMap<[u8; 32], Instant>>,
}

impl Proxy {
    /// The proxy to `upstream`, trusting `ca_file`'s roots instead of the
    /// system's when given, each connection to it set up within
    /// `connect_bound` or given up (#401).
    pub(super) fn new(
        upstream: &str,
        ca_file: Option<&Path>,
        connect_bound: Duration,
        store: Arc<Store>,
    ) -> Result<Self> {
        // The job's own requests: never follow a redirect for it, never
        // decompress what it gets.
        let mut client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(connect_bound);
        if let Some(ca_file) = ca_file {
            let pem = std::fs::read(ca_file)
                .with_context(|| format!("cannot read {}", ca_file.display()))?;
            client = client.tls_certs_only(reqwest::Certificate::from_pem_bundle(&pem)?);
        }
        Ok(Self {
            client: client.build()?,
            upstream: upstream.to_owned(),
            store,
            retry_waits: store::RETRY_WAITS.to_vec(),
            buffer: PASS_THROUGH_BUFFER,
            stall_limit: super::DEFAULT_STALL_LIMIT,
            held: Arc::new(Semaphore::new(PASS_THROUGH_HELD)),
            held_limit: PASS_THROUGH_HELD,
            authorized: Mutex::new(HashMap::new()),
        })
    }

    /// How a fetch passed through is sent again (#385): after each of
    /// `waits`, its answer held up to `buffer` bytes, at most `held`
    /// answers at once, cut short once it sends nothing for `stall_limit`.
    #[must_use]
    pub(super) fn with_retries(
        mut self,
        waits: Vec<Duration>,
        buffer: usize,
        held: usize,
        stall_limit: Duration,
    ) -> Self {
        self.retry_waits = waits;
        self.buffer = buffer;
        self.held = Arc::new(Semaphore::new(held));
        self.held_limit = held;
        self.stall_limit = stall_limit;
        self
    }

    /// Answers one request from a runner.
    pub(super) async fn route(self: Arc<Self>, request: Request<Incoming>) -> Response<Body> {
        let (parts, body) = request.into_parts();
        let Some(mirror) = self.upload_pack(&parts) else {
            let body = Streamed(Arc::new(Mutex::new(body)));
            return self
                .pass_through(parts, || reqwest::Body::wrap(body.clone()))
                .await;
        };
        let Ok(body) = Limited::new(body, MAX_REQUEST).collect().await else {
            return text(StatusCode::PAYLOAD_TOO_LARGE, "The request is too large.\n");
        };
        let body = body.to_bytes();
        match self.from_mirror(&parts, &mirror, &body).await {
            Ok(response) => response,
            Err(Declined::NotAFetch) => {
                self.pass_through(parts, || reqwest::Body::from(body.clone()))
                    .await
            }
            Err(Declined::Fetch(why)) => self.pass_fetch(parts, body, &why).await,
        }
    }

    /// The repository of a protocol v2 upload-pack call, the only kind a
    /// mirror may answer.
    fn upload_pack(&self, parts: &Parts) -> Option<Mirror> {
        let version_2 = parts
            .headers
            .get_all("git-protocol")
            .iter()
            .filter_map(|value| value.to_str().ok())
            .flat_map(|value| value.split(':'))
            .any(|field| field.trim() == "version=2");
        let request = parts
            .headers
            .get(header::CONTENT_TYPE)
            .is_some_and(|kind| kind == UPLOAD_PACK_REQUEST);
        if parts.method != Method::POST || !version_2 || !request {
            return None;
        }
        self.repository(parts.uri.path(), "git-upload-pack")
    }

    /// The repository of `/<owner>/<repo>[.git]/<service>`.
    fn repository(&self, path: &str, service: &str) -> Option<Mirror> {
        let mut segments = path.strip_prefix('/')?.splitn(3, '/');
        let (owner, repo) = (segments.next()?, segments.next()?);
        (segments.next()? == service).then(|| Mirror::of(&self.store.root, owner, repo))?
    }

    /// The mirror's answer to an upload-pack call, or why it is GitHub's.
    async fn from_mirror(
        self: &Arc<Self>,
        parts: &Parts,
        mirror: &Mirror,
        body: &Bytes,
    ) -> Result<Response<Body>, Declined> {
        let request = decoded(&parts.headers, body)
            .ok_or_else(|| Declined::Fetch("a body the cache cannot decode".to_owned()))?;
        let fetch = protocol::servable(&request)?;
        let credential = parts.headers.get(header::AUTHORIZATION);
        match self.authorize(parts, mirror, credential).await {
            Authorization::Allowed => {}
            Authorization::Refused(response) => {
                tracing::debug!("Git cache: GitHub refused a job {}; relayed", mirror.name());
                return Ok(response);
            }
            Authorization::Unknown => {
                return Err(Declined::Fetch(
                    "GitHub gave no clear answer whether the job may read the repository"
                        .to_owned(),
                ));
            }
        }
        let credential = match credential {
            Some(value) => Some(SecretString::from(
                value
                    .to_str()
                    .map_err(|_| {
                        Declined::Fetch("an Authorization header that is not text".to_owned())
                    })?
                    .to_owned(),
            )),
            None => None,
        };
        // The job is at its checkout, normally its first step (#413).
        crate::activity::starts().happened();
        let held = self
            .store
            .ready(mirror, &fetch.wants, fetch.history, credential.as_ref())
            .await?;
        let served = Served {
            mirror: mirror.name(),
            shape: fetch.shape.to_string(),
            store: Arc::clone(&self.store),
        };
        let response = serve(&mirror.path, request, held, served)
            .await
            .ok_or_else(|| Declined::Fetch("the mirror's upload-pack gave nothing".to_owned()))?;
        self.store.used(&mirror.path, &fetch.wants);
        Ok(response)
    }

    /// Whether GitHub lets `credential` read `mirror`: the same
    /// `info/refs` call git starts a fetch with, remembered for a while.
    async fn authorize(
        &self,
        parts: &Parts,
        mirror: &Mirror,
        credential: Option<&HeaderValue>,
    ) -> Authorization {
        let key = key(credential, mirror);
        if self.recently_authorized(&key) {
            return Authorization::Allowed;
        }
        let url = format!(
            "{}/{}/{}.git/info/refs?service=git-upload-pack",
            self.upstream, mirror.owner, mirror.repo
        );
        let request = || {
            let mut request = self.client.get(&url).header("git-protocol", "version=2");
            if let Some(agent) = parts.headers.get(header::USER_AGENT) {
                request = request.header(header::USER_AGENT, agent.clone());
            }
            if let Some(credential) = credential {
                let mut credential = credential.clone();
                credential.set_sensitive(true);
                request = request.header(header::AUTHORIZATION, credential);
            }
            request
        };
        let response = match tokio::time::timeout(CHECK_TIMEOUT, send(request)).await {
            Ok(Ok(response)) => response,
            Ok(Err(error)) => {
                tracing::debug!(
                    "Git cache: cannot ask GitHub about {}: {}",
                    mirror.name(),
                    error.without_url()
                );
                return Authorization::Unknown;
            }
            Err(_) => return Authorization::Unknown,
        };
        let status = response.status();
        if status.is_success() {
            // A few hundred bytes; read so the connection is reused.
            let _ = response.bytes().await;
            self.remember(key);
            return Authorization::Allowed;
        }
        if matches!(
            status,
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::NOT_FOUND
        ) {
            return Authorization::Refused(relay_refusal(response).await);
        }
        Authorization::Unknown
    }

    /// The refs of `mirror`'s repository whose names start with one of
    /// `prefixes`, as GitHub lists them now, `(name, object id)`: for a
    /// warm-up (#323), as git asks (`info/refs`, then a protocol v2
    /// `ls-refs` naming the prefixes), with no credential, or with the whole
    /// `Authorization` value of the GitHub App's token, `credential`, as a
    /// sensitive header (#327). A yes to it is never remembered for a job.
    /// At most [`LIST_TIMEOUT`].
    pub(super) async fn list(
        &self,
        mirror: &Mirror,
        prefixes: &[&str],
        credential: Option<&SecretString>,
    ) -> Result<Vec<(String, String)>, Unlisted> {
        let credential = credential
            .map(|credential| {
                let mut value =
                    HeaderValue::from_str(credential.expose_secret()).map_err(|_| {
                        Unlisted::Failed(anyhow::anyhow!("the App's token is not a header value"))
                    })?;
                value.set_sensitive(true);
                Ok(value)
            })
            .transpose()?;
        tokio::time::timeout(
            LIST_TIMEOUT,
            self.listing(mirror, prefixes, credential.as_ref()),
        )
        .await
        .map_err(|_| {
            Unlisted::Failed(anyhow::anyhow!(
                "GitHub listed no refs within {LIST_TIMEOUT:?}"
            ))
        })?
    }

    /// [`Proxy::list`]'s requests.
    async fn listing(
        &self,
        mirror: &Mirror,
        prefixes: &[&str],
        credential: Option<&HeaderValue>,
    ) -> Result<Vec<(String, String)>, Unlisted> {
        let failed = |error: reqwest::Error| Unlisted::Failed(error.without_url().into());
        let credentialed = |request: reqwest::RequestBuilder| match credential {
            Some(credential) => request.header(header::AUTHORIZATION, credential.clone()),
            None => request,
        };
        let base = format!("{}/{}/{}.git", self.upstream, mirror.owner, mirror.repo);
        let advertised = send(|| {
            credentialed(
                self.client
                    .get(format!("{base}/info/refs?service=git-upload-pack"))
                    .header("git-protocol", "version=2")
                    .header(header::USER_AGENT, CACHE_AGENT),
            )
        })
        .await
        .map_err(failed)?;
        listable_with(advertised.status(), credential.is_some())?;
        let advertisement = limited(advertised, MAX_LISTING).await.map_err(failed)?;
        if !advertisement
            .windows(b"version 2".len())
            .any(|window| window == b"version 2")
        {
            return Err(Unlisted::Failed(anyhow::anyhow!(
                "GitHub did not answer in protocol v2"
            )));
        }
        let answer = send(|| {
            credentialed(
                self.client
                    .post(format!("{base}/git-upload-pack"))
                    .header("git-protocol", "version=2")
                    .header(header::USER_AGENT, CACHE_AGENT)
                    .header(header::CONTENT_TYPE, UPLOAD_PACK_REQUEST)
                    .header(header::ACCEPT, UPLOAD_PACK_RESULT)
                    .body(protocol::ls_refs(prefixes)),
            )
        })
        .await
        .map_err(failed)?;
        listable_with(answer.status(), credential.is_some())?;
        let listing = limited(answer, MAX_LISTING).await.map_err(failed)?;
        protocol::listed(&listing)
            .ok_or_else(|| Unlisted::Failed(anyhow::anyhow!("GitHub's listing could not be read")))
    }

    fn recently_authorized(&self, key: &[u8; 32]) -> bool {
        lock(&self.authorized)
            .get(key)
            .is_some_and(|at| at.elapsed() < AUTHORIZED_FOR)
    }

    fn remember(&self, key: [u8; 32]) {
        let mut authorized = lock(&self.authorized);
        if authorized.len() >= 4096 {
            authorized.retain(|_, at| at.elapsed() < AUTHORIZED_FOR);
        }
        authorized.insert(key, Instant::now());
    }

    /// Sends the request to GitHub as it came and its answer back as it
    /// came, logged at debug. A fetch the mirror did not answer goes through
    /// [`Proxy::pass_fetch`] instead. `body` gives the request's body, once
    /// per connection tried: nothing of it is read before one is set up.
    async fn pass_through(&self, parts: Parts, body: impl Fn() -> reqwest::Body) -> Response<Body> {
        let path = parts.uri.path_and_query().map_or("/", |path| path.as_str());
        let url = format!("{}{path}", self.upstream);
        // GitHub's answer to git's own `info/refs` call is the authorization
        // check for this header and repository.
        let advertised = (parts.method == Method::GET
            && parts.uri.query().is_some_and(|query| {
                query
                    .split('&')
                    .any(|field| field == "service=git-upload-pack")
            }))
        .then(|| self.repository(parts.uri.path(), "info/refs"))
        .flatten()
        .map(|mirror| key(parts.headers.get(header::AUTHORIZATION), &mirror));
        let mut headers = parts.headers;
        strip(&mut headers);
        headers.remove(header::HOST);
        if let Some(credential) = headers.get_mut(header::AUTHORIZATION) {
            credential.set_sensitive(true);
        }
        let request = || {
            self.client
                .request(parts.method.clone(), &url)
                .headers(headers.clone())
                .body(body())
        };
        match send(request).await {
            Ok(response) => {
                if let Some(key) = advertised.filter(|_| response.status().is_success()) {
                    self.remember(key);
                }
                tracing::debug!(
                    "Git cache: passed {} {} to GitHub: {}",
                    parts.method,
                    parts.uri.path(),
                    response.status()
                );
                let mut response: Response<reqwest::Body> = response.into();
                strip(response.headers_mut());
                response.map(|body| body.map_err(BoxError::from).boxed_unsync())
            }
            Err(error) => {
                tracing::warn!(
                    "Git cache: cannot reach GitHub for {} {}: {}",
                    parts.method,
                    parts.uri.path(),
                    error.without_url()
                );
                text(
                    StatusCode::BAD_GATEWAY,
                    "The GridOps Git cache cannot reach GitHub.\n",
                )
            }
        }
    }

    /// Sends a fetch the mirror did not answer, for `why`, to GitHub as it
    /// came (`parts` and its whole `body`), and relays GitHub's answer once
    /// it holds all of it (#385). An answer cut short, or one that sends
    /// nothing for the stall limit, and a 5xx or 429, are asked for again
    /// after each of the retry waits; any other answer, a 4xx refusal
    /// included, is relayed as GitHub gave it. An answer over the buffer is
    /// relayed from there on as it comes, and is not asked for again. Logged
    /// once, as a warning, with why.
    async fn pass_fetch(&self, parts: Parts, body: Bytes, why: &str) -> Response<Body> {
        let path = parts.uri.path_and_query().map_or("/", |path| path.as_str());
        let url = format!("{}{path}", self.upstream);
        let mut headers = parts.headers.clone();
        strip(&mut headers);
        headers.remove(header::HOST);
        if let Some(credential) = headers.get_mut(header::AUTHORIZATION) {
            credential.set_sensitive(true);
        }
        // Held answers are capped in number, so their memory is bounded; past
        // the cap the fetch is relayed as it comes, as before #385.
        let Ok(permit) = Arc::clone(&self.held).try_acquire_owned() else {
            tracing::warn!(
                "Git cache: passed a fetch of {} to GitHub ({why}); {} answers are held already, so this one is relayed as it comes and cannot be asked for again",
                parts.uri.path(),
                self.held_limit
            );
            return self
                .pass_through(parts, || reqwest::Body::from(body.clone()))
                .await;
        };
        let permit = Arc::new(permit);
        let attempts = self.retry_waits.len() + 1;
        let mut attempt = 1;
        loop {
            let request = || {
                self.client
                    .request(parts.method.clone(), &url)
                    .headers(headers.clone())
                    .body(body.clone())
            };
            let outcome = self.held_answer(request, &permit).await;
            let again = match &outcome {
                Answer::Whole(response) => {
                    let status = response.status();
                    (status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS)
                        .then(|| status.to_string())
                }
                Answer::Over(_) => None,
                Answer::Failed(error) => Some(format!("{error:#}")),
            };
            let wait = again
                .as_ref()
                .and_then(|_| self.retry_waits.get(attempt - 1).copied());
            if let (Some(failure), Some(wait)) = (again, wait) {
                tracing::info!(
                    "Git cache: GitHub's answer to a fetch of {} passed through failed (attempt {attempt} of {attempts}); asking again in {wait:?}: {failure}",
                    parts.uri.path()
                );
                tokio::time::sleep(wait).await;
                attempt += 1;
                continue;
            }
            let tried = if attempt > 1 {
                format!(" after {attempt} attempts")
            } else {
                String::new()
            };
            return match outcome {
                Answer::Whole(response) => {
                    tracing::warn!(
                        "Git cache: passed a fetch of {} to GitHub ({why}): {}{tried}",
                        parts.uri.path(),
                        response.status()
                    );
                    response
                }
                Answer::Over(response) => {
                    tracing::warn!(
                        "Git cache: passed a fetch of {} to GitHub ({why}): {}{tried}; its answer is over the {} byte buffer, so the rest is relayed as it comes and cannot be asked for again",
                        parts.uri.path(),
                        response.status(),
                        self.buffer
                    );
                    response
                }
                Answer::Failed(error) => {
                    tracing::warn!(
                        "Git cache: cannot get GitHub's answer to a fetch of {} passed through ({why}){tried}: {error:#}",
                        parts.uri.path()
                    );
                    text(
                        StatusCode::BAD_GATEWAY,
                        "The GridOps Git cache cannot reach GitHub.\n",
                    )
                }
            };
        }
    }

    /// GitHub's answer to `request`, held whole when it fits the buffer.
    /// The held chunks are kept as GitHub sent them, never copied into one
    /// growing buffer, and `permit` goes with the body to the job, so it is
    /// let go only once the job's copy is gone.
    async fn held_answer(
        &self,
        request: impl Fn() -> reqwest::RequestBuilder,
        permit: &Arc<OwnedSemaphorePermit>,
    ) -> Answer {
        let mut response = match send(request).await {
            Ok(response) => response,
            Err(error) => return Answer::Failed(error.without_url().into()),
        };
        let mut held: std::collections::VecDeque<Bytes> = std::collections::VecDeque::new();
        let mut size = 0;
        loop {
            let chunk = match tokio::time::timeout(self.stall_limit, response.chunk()).await {
                Ok(Ok(chunk)) => chunk,
                Ok(Err(error)) => {
                    return Answer::Failed(
                        anyhow::Error::from(error.without_url())
                            .context("its answer was cut short"),
                    );
                }
                Err(_) => {
                    return Answer::Failed(anyhow::anyhow!(
                        "its answer sent nothing for {:?}",
                        self.stall_limit
                    ));
                }
            };
            let Some(chunk) = chunk else {
                let body = Held {
                    chunks: held,
                    _permit: Arc::clone(permit),
                };
                return Answer::Whole(relayed(&response, body.boxed_unsync()));
            };
            size += chunk.len();
            held.push_back(chunk);
            if size > self.buffer {
                // Too big to hold: what is held, then the rest as it comes.
                let (sender, receiver) = mpsc::channel::<std::io::Result<Bytes>>(16);
                let head = relayed(&response, Channel(receiver).boxed_unsync());
                let permit = Arc::clone(permit);
                tokio::spawn(async move {
                    let _permit = permit;
                    for chunk in held {
                        if sender.send(Ok(chunk)).await.is_err() {
                            return;
                        }
                    }
                    loop {
                        let next = match response.chunk().await {
                            Ok(Some(chunk)) => Ok(chunk),
                            Ok(None) => return,
                            Err(error) => Err(std::io::Error::other(error.without_url())),
                        };
                        let failed = next.is_err();
                        if sender.send(next).await.is_err() || failed {
                            return;
                        }
                    }
                });
                return Answer::Over(head);
            }
        }
    }
}

/// GitHub's answer to `request`, made and sent again on a new connection
/// while it gets none (#401).
async fn send(request: impl Fn() -> reqwest::RequestBuilder) -> reqwest::Result<reqwest::Response> {
    connect::retried(|| request().send(), reqwest::Error::is_connect).await
}

/// GitHub's answer to a fetch passed through ([`Proxy::held_answer`]).
enum Answer {
    /// All of it, held.
    Whole(Response<Body>),
    /// Over the buffer: what was held, then the rest as it comes.
    Over(Response<Body>),
    /// No answer, or one cut short or stalled.
    Failed(anyhow::Error),
}

/// `body` as the answer to the job, with the status and headers of GitHub's
/// `response` but those that belong to one connection.
fn relayed(response: &reqwest::Response, body: Body) -> Response<Body> {
    let mut relayed = Response::new(body);
    *relayed.status_mut() = response.status();
    *relayed.headers_mut() = response.headers().clone();
    strip(relayed.headers_mut());
    relayed
}

/// Whether GitHub's answer to a warm-up's listing request with no
/// credential, `status`, is one to read: a refusal (401, 404) and any other
/// failure, a 403 included, are not.
fn listable(status: StatusCode) -> Result<(), Unlisted> {
    if matches!(status, StatusCode::UNAUTHORIZED | StatusCode::NOT_FOUND) {
        return Err(Unlisted::Refused(status));
    }
    if !status.is_success() {
        return Err(Unlisted::Failed(anyhow::anyhow!(
            "GitHub answered {status}"
        )));
    }
    Ok(())
}

/// [`listable`], for a listing request that carried the GitHub App's token
/// when `credentialed` (#327). Then every answer but a success is a failure
/// that backs off and names the status, a refusal (401, 403, 404) included:
/// the repository is warmed again later, never skipped until the agent
/// restarts.
fn listable_with(status: StatusCode, credentialed: bool) -> Result<(), Unlisted> {
    if credentialed && !status.is_success() {
        return Err(Unlisted::Failed(anyhow::anyhow!(
            "GitHub answered {status} to the App's token"
        )));
    }
    listable(status)
}

/// `response`'s body, read to its end, or its first `max` bytes and more.
async fn limited(mut response: reqwest::Response, max: usize) -> reqwest::Result<Vec<u8>> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        body.extend_from_slice(&chunk);
        if body.len() > max {
            break;
        }
    }
    Ok(body)
}

/// What identifies GitHub's yes: the header (or its absence, for a public
/// repository) and the repository, digested so no header is kept.
fn key(credential: Option<&HeaderValue>, mirror: &Mirror) -> [u8; 32] {
    let mut digest = Sha256::new();
    digest.update(credential.map_or(&[][..], HeaderValue::as_bytes));
    digest.update([0]);
    digest.update(mirror.name().as_bytes());
    digest.finalize().into()
}

/// The request body as upload-pack reads it: as sent, or gunzipped (git
/// compresses a request over 1 KiB). `None` for anything else.
fn decoded(headers: &HeaderMap, body: &Bytes) -> Option<Vec<u8>> {
    let Some(encoding) = headers.get(header::CONTENT_ENCODING) else {
        return Some(body.to_vec());
    };
    let encoding = encoding.to_str().ok()?.trim();
    if !encoding.eq_ignore_ascii_case("gzip") && !encoding.eq_ignore_ascii_case("x-gzip") {
        return None;
    }
    let mut plain = Vec::new();
    flate2::read::GzDecoder::new(&body[..])
        .take(MAX_REQUEST as u64 + 1)
        .read_to_end(&mut plain)
        .ok()?;
    (plain.len() <= MAX_REQUEST).then_some(plain)
}

/// What a mirror answered, for the line logged once it is sent.
struct Served {
    /// `owner/repo`.
    mirror: String,
    /// The fetch's shape ([`protocol::Shape`]).
    shape: String,
    /// Told when upload-pack fails on the mirror after it started sending.
    store: Arc<Store>,
}

/// The mirror's `upload-pack` answer to `request`, streamed, holding the
/// mirror (`held`) until it is sent, then logged as `served`. `None` when
/// upload-pack fails before it says anything, so GitHub can answer instead.
/// When it fails after that, the job's fetch fails: that is a warning, and
/// the mirror's history is served again only once a check of it passes.
async fn serve(
    path: &Path,
    request: Vec<u8>,
    held: tokio::sync::OwnedRwLockReadGuard<()>,
    served: Served,
) -> Option<Response<Body>> {
    let mut child = match store::upload_pack(path).spawn() {
        Ok(child) => child,
        Err(error) => {
            tracing::warn!("Git cache: cannot run `git upload-pack`: {error}");
            return None;
        }
    };
    let (mut stdin, mut stdout, mut stderr) = (
        child.stdin.take()?,
        child.stdout.take()?,
        child.stderr.take()?,
    );
    tokio::spawn(async move {
        // A pack the client no longer wants ends this early; that's fine.
        let _ = stdin.write_all(&request).await;
    });
    let complaint = tokio::spawn(async move {
        let mut complaint = Vec::new();
        let _ = (&mut stderr).take(4096).read_to_end(&mut complaint).await;
        // Keep draining, so a chatty upload-pack never blocks on it.
        let _ = tokio::io::copy(&mut stderr, &mut tokio::io::sink()).await;
        String::from_utf8_lossy(&complaint).trim().to_owned()
    });
    let mut chunk = vec![0; 64 << 10];
    let first = match stdout.read(&mut chunk).await {
        Ok(0) | Err(_) => {
            let status = child.wait().await;
            tracing::debug!(
                "Git cache: upload-pack in {} gave nothing ({status:?}): {}",
                path.display(),
                complaint.await.unwrap_or_default()
            );
            return None;
        }
        Ok(read) => Bytes::copy_from_slice(&chunk[..read]),
    };
    let (sender, receiver) = mpsc::channel::<std::io::Result<Bytes>>(16);
    let path = path.to_path_buf();
    tokio::spawn(async move {
        let _held = held;
        let mut sent: usize = 0;
        let mut whole = true;
        // The cache stopped upload-pack itself: not upload-pack's failure.
        let mut stopped = false;
        let mut next = Some(Ok(first));
        while let Some(item) = next.take() {
            let length = item.as_ref().map_or(0, Bytes::len);
            let failed = item.is_err();
            if sender.send(item).await.is_err() || failed {
                // The runner went away: stop making its pack.
                let _ = child.start_kill();
                whole = false;
                stopped = true;
                break;
            }
            sent = sent.saturating_add(length);
            next = match stdout.read(&mut chunk).await {
                Ok(0) => None,
                Ok(read) => Some(Ok(Bytes::copy_from_slice(&chunk[..read]))),
                Err(error) => Some(Err(error)),
            };
        }
        let Served {
            mirror,
            shape,
            store,
        } = served;
        match child.wait().await {
            Ok(status) if status.success() => {}
            status if stopped => {
                tracing::debug!(
                    "Git cache: upload-pack in {} ended {status:?}: {}",
                    path.display(),
                    complaint.await.unwrap_or_default()
                );
            }
            status => {
                whole = false;
                store.unverify(&path);
                tracing::warn!(
                    "Git cache: upload-pack on the mirror of {mirror} failed after it started sending ({status:?}): {}; its history is checked again before it is served",
                    complaint.await.unwrap_or_default()
                );
            }
        }
        let ended = if whole { "" } else { ", cut short" };
        tracing::info!(
            "Git cache: served a {shape} fetch of {mirror} from its mirror: {sent} bytes{ended}"
        );
    });
    let mut response = Response::new(Channel(receiver).boxed_unsync());
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(UPLOAD_PACK_RESULT),
    );
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-cache, max-age=0, must-revalidate"),
    );
    Some(response)
}

/// GitHub's refusal, as it gave it: its status, what says how to
/// authenticate, and (some of) its body.
async fn relay_refusal(response: reqwest::Response) -> Response<Body> {
    let status = response.status();
    let kept: Vec<(HeaderName, HeaderValue)> = [header::WWW_AUTHENTICATE, header::CONTENT_TYPE]
        .into_iter()
        .flat_map(|name| {
            response
                .headers()
                .get_all(&name)
                .iter()
                .map(|value| (name.clone(), value.clone()))
                .collect::<Vec<_>>()
        })
        .collect();
    let body = response.bytes().await.unwrap_or_default();
    let body = body.slice(..body.len().min(MAX_REFUSAL));
    let mut relayed = Response::new(full(body));
    *relayed.status_mut() = status;
    for (name, value) in kept {
        relayed.headers_mut().append(name, value);
    }
    relayed
}

/// Removes the headers that belong to one connection, and those the
/// `Connection` header names.
fn strip(headers: &mut HeaderMap) {
    let named: Vec<String> = headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(|name| name.trim().to_ascii_lowercase())
        .filter(|name| !name.is_empty())
        .collect();
    for name in HOP_BY_HOP
        .iter()
        .copied()
        .chain(named.iter().map(String::as_str))
    {
        headers.remove(name);
    }
}

fn full(bytes: Bytes) -> Body {
    Full::new(bytes)
        .map_err(|never| match never {})
        .boxed_unsync()
}

fn text(status: StatusCode, message: &'static str) -> Response<Body> {
    let mut response = Response::new(full(Bytes::from_static(message.as_bytes())));
    *response.status_mut() = status;
    response
}

/// A body fed by a channel, so a pack is sent as upload-pack makes it.
/// GitHub's whole answer to a fetch passed through, as the chunks it came
/// in, with the permit that counts it among the answers held (#385).
struct Held {
    chunks: std::collections::VecDeque<Bytes>,
    _permit: Arc<OwnedSemaphorePermit>,
}

impl hyper::body::Body for Held {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        _context: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
        Poll::Ready(self.chunks.pop_front().map(|chunk| Ok(Frame::data(chunk))))
    }

    fn is_end_stream(&self) -> bool {
        self.chunks.is_empty()
    }
}

/// A job's request body, passed to GitHub as it comes. Shared, so a request
/// that got no connection, which has read none of it, leaves it whole for the
/// next (#401).
#[derive(Clone)]
struct Streamed(Arc<Mutex<Incoming>>);

impl hyper::body::Body for Streamed {
    type Data = Bytes;
    type Error = hyper::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, hyper::Error>>> {
        Pin::new(&mut *lock(&self.0)).poll_frame(context)
    }

    fn is_end_stream(&self) -> bool {
        lock(&self.0).is_end_stream()
    }

    fn size_hint(&self) -> hyper::body::SizeHint {
        lock(&self.0).size_hint()
    }
}

struct Channel(mpsc::Receiver<std::io::Result<Bytes>>);

impl hyper::body::Body for Channel {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
        self.0
            .poll_recv(context)
            .map(|item| item.map(|chunk| chunk.map(Frame::data).map_err(BoxError::from)))
    }
}

#[cfg(test)]
mod starts_tests;

#[cfg(test)]
mod listable_tests {
    use hyper::StatusCode;

    use super::{Unlisted, listable};

    /// A 401 or 404 to a warm-up's listing is a refusal: the repository is
    /// not warmed again until the agent restarts.
    #[test]
    fn a_401_or_404_is_a_refusal() {
        for status in [StatusCode::UNAUTHORIZED, StatusCode::NOT_FOUND] {
            assert!(matches!(listable(status), Err(Unlisted::Refused(s)) if s == status));
        }
    }

    /// GitHub answers 403 (and 429) to a request over its rate limit, so one
    /// throttled listing backs off and is tried again, not refused for good.
    #[test]
    fn a_403_or_429_is_a_failure_that_backs_off() {
        for status in [StatusCode::FORBIDDEN, StatusCode::TOO_MANY_REQUESTS] {
            assert!(matches!(listable(status), Err(Unlisted::Failed(_))));
        }
    }

    #[test]
    fn a_success_is_listable() {
        assert!(listable(StatusCode::OK).is_ok());
    }
}
