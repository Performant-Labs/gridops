//! #344 (a): the daily cache-gate scan, through a stand-in GitHub (the App's
//! token endpoint and the contents API) and the real database.
//!
//! The contract these tests pin, beyond `gridops_core::cache_gate` (see
//! `crates/gridops-core/tests/cache_gate.rs`):
//! - `crate::cache_gate_scan::scan_once(&app, now) -> Result<ScanPass>` runs
//!   one scan at `now` (epoch ms): every repository with a job on a `GridOps`
//!   runner in the 30 days before `now`, read from its default branch, checked,
//!   and written. `ScanPass` (with `Debug`) has three unit variants: `Off` (no `GridOps` App
//!   credential), `RateLimited` (the pass stopped on a rate limit; resume next
//!   day) or `Finished`.
//! - The credential is the reconciler's `GridOps` App (runtime secret, then
//!   `Config`). Each repository gets its own token:
//!   `POST /app/installations/{installation}/access_tokens` with
//!   `{"repositories":[<name>],"permissions":{"contents":"read"}}`. The
//!   stand-in refuses any other body.
//! - Files are read through the contents API with that token:
//!   `GET /repos/{owner}/{repo}/contents/{path}` (a directory lists its
//!   entries; a file comes base64-encoded, or raw with a `raw` Accept), and
//!   `GET /repos/{owner}/{repo}`. Every answer carries GitHub's
//!   `x-ratelimit-*` headers, so a plain 403 has a non-zero
//!   `x-ratelimit-remaining`.
//! - Migration 0061's tables, as the brief's "Concern seam" (a) and A's
//!   warnings 1 to 3 settle them (only these columns are read or written
//!   here):
//!   - `cache_gate_scans(repository_id, scanned_at, outcome, reason,
//!     unscanned_since)`, one row per repository: `outcome` is `scanned` or
//!     `unscanned`; `reason` and `unscanned_since` are set only when
//!     unscanned, and `unscanned_since` is kept across scans that still
//!     can't read it;
//!   - `cache_gate_findings(repository_id, file, job, step, rule, message,
//!     first_seen_at)`: a finding's rendered message, and its first sighting
//!     kept across scans; an unparsable file is a row with rule
//!     `parse-error` and no job or step.

use super::*;
use crate::cache_gate_scan::{ScanPass, scan_once};
use axum::{
    Json, Router,
    extract::{Path as UrlPath, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse as _, Response},
    routing::{get, post},
};
use base64::Engine as _;
use gridops_core::cache_gate::{StoredFinding, Unscanned, check, concerns};
use gridops_core::connect_database_path;
use gridops_core::fleet_health::Concern;
use gridops_core::fleet_health::testdata::{self, SeededFleet};
use rsa::pkcs1::{EncodeRsaPrivateKey as _, LineEnding};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::sync::{Mutex, PoisonError};
use tracing::instrument::WithSubscriber as _;

const APP_ID: &str = "1";
const DAY: i64 = 86_400_000;
/// An installation in the database the stand-in has never heard of: the App
/// is not installed there.
const UNINSTALLED: i64 = 7_777;

type Tree = BTreeMap<String, Vec<u8>>;

/// How the stand-in answers for one repository.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Readable,
    /// Every read answers 404, as GitHub does for a repository that is gone.
    Gone,
    /// Every read answers 403 "Resource not accessible by integration", with
    /// rate limit to spare.
    Forbidden,
    /// The token endpoint refuses this repository's token (the installation
    /// has not accepted Contents).
    MintRefused,
}

/// How a rate-limited read is answered.
#[derive(Clone, Copy, Debug)]
enum RateLimit {
    /// The primary limit: 403 with `x-ratelimit-remaining: 0`.
    Primary,
    /// A secondary limit: 429 with `retry-after`.
    Secondary,
}

struct StandInRepository {
    installation: i64,
    name: String,
    tree: Tree,
    mode: Mode,
}

/// One request the stand-in got, in arrival order.
#[derive(Clone, Debug)]
struct Seen {
    repository: Option<String>,
    request: String,
    status: u16,
    rate_limited: bool,
    /// Why the stand-in refused it, when that is the scan's mistake.
    problem: Option<String>,
}

#[derive(Default)]
struct StandInState {
    /// The installations the App is on; a token for any other is 404.
    installations: BTreeSet<i64>,
    repositories: BTreeMap<String, StandInRepository>,
    rate_limit: Option<RateLimit>,
    /// Token → the repository it was minted for.
    tokens: BTreeMap<String, String>,
    jwts: Vec<String>,
    seen: Vec<Seen>,
}

#[derive(Clone, Default)]
struct StandIn(Arc<Mutex<StandInState>>);

impl StandIn {
    fn state(&self) -> std::sync::MutexGuard<'_, StandInState> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn seen(&self) -> Vec<Seen> {
        self.state().seen.clone()
    }

    /// The repositories the scan asked anything about (a token or a read).
    fn touched(&self) -> BTreeSet<String> {
        self.seen()
            .into_iter()
            .filter_map(|seen| seen.repository)
            .collect()
    }

    fn problems(&self) -> Vec<String> {
        self.seen()
            .into_iter()
            .filter_map(|seen| {
                seen.problem
                    .map(|problem| format!("{}: {problem}", seen.request))
            })
            .collect()
    }

    fn describe(&self) -> String {
        self.seen()
            .iter()
            .map(|seen| {
                format!(
                    "  {} -> {}{}{}",
                    seen.request,
                    seen.status,
                    if seen.rate_limited {
                        " (rate limited)"
                    } else {
                        ""
                    },
                    seen.problem
                        .as_deref()
                        .map(|problem| format!(" [{problem}]"))
                        .unwrap_or_default()
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The repositories asked about for the first time after the first
    /// rate-limited answer: a pass that stops on a rate limit starts no
    /// repository after it.
    fn started_after_rate_limit(&self) -> Vec<String> {
        let mut before = BTreeSet::new();
        let mut limited = false;
        let mut after = Vec::new();
        for seen in self.seen() {
            if let Some(repository) = seen.repository {
                if limited && !before.contains(&repository) {
                    after.push(repository.clone());
                }
                before.insert(repository);
            }
            limited |= seen.rate_limited;
        }
        after
    }

    fn secrets(&self) -> Vec<String> {
        let state = self.state();
        state
            .tokens
            .keys()
            .cloned()
            .chain(state.jwts.iter().cloned())
            .collect()
    }

    fn record(&self, seen: Seen) {
        self.state().seen.push(seen);
    }

    fn set_tree(&self, repository: &str, tree: Tree) {
        if let Some(entry) = self.state().repositories.get_mut(repository) {
            entry.tree = tree;
        }
    }

    fn set_mode(&self, repository: &str, mode: Mode) {
        if let Some(entry) = self.state().repositories.get_mut(repository) {
            entry.mode = mode;
        }
    }
}

fn rate_headers(remaining: u32) -> [(&'static str, String); 4] {
    let reset = chrono::Utc::now().timestamp() + 3_600;
    [
        ("x-ratelimit-limit", "5000".to_owned()),
        ("x-ratelimit-remaining", remaining.to_string()),
        ("x-ratelimit-used", (5_000 - remaining).to_string()),
        ("x-ratelimit-reset", reset.to_string()),
    ]
}

fn answer(status: StatusCode, body: &Value) -> Response {
    let mut response = (status, Json(body.clone())).into_response();
    for (name, value) in rate_headers(4_999) {
        if let Ok(value) = HeaderValue::from_str(&value) {
            response.headers_mut().insert(name, value);
        }
    }
    response
}

fn not_found() -> Response {
    answer(
        StatusCode::NOT_FOUND,
        &json!({"message": "Not Found", "documentation_url": "https://docs.github.com/rest"}),
    )
}

fn rate_limited(limit: RateLimit) -> Response {
    let (status, message) = match limit {
        RateLimit::Primary => (
            StatusCode::FORBIDDEN,
            "API rate limit exceeded for installation ID 4242.",
        ),
        RateLimit::Secondary => (
            StatusCode::TOO_MANY_REQUESTS,
            "You have exceeded a secondary rate limit. Please wait a few minutes before you try again.",
        ),
    };
    let mut response = (status, Json(json!({"message": message}))).into_response();
    let headers = response.headers_mut();
    for (name, value) in rate_headers(match limit {
        RateLimit::Primary => 0,
        RateLimit::Secondary => 4_000,
    }) {
        if let Ok(value) = HeaderValue::from_str(&value) {
            headers.insert(name, value);
        }
    }
    if matches!(limit, RateLimit::Secondary) {
        headers.insert("retry-after", HeaderValue::from_static("60"));
    }
    response
}

/// `iss` of a JWT, unverified (the stand-in only checks who it claims to be).
fn jwt_issuer(jwt: &str) -> Option<String> {
    let payload = jwt.split('.').nth(1)?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload.trim_end_matches('='))
        .ok()?;
    let claims: Value = serde_json::from_slice(&bytes).ok()?;
    match &claims["iss"] {
        Value::String(issuer) => Some(issuer.clone()),
        Value::Number(issuer) => Some(issuer.to_string()),
        _ => None,
    }
}

fn credential(headers: &HeaderMap) -> Option<String> {
    let value = headers.get("authorization")?.to_str().ok()?;
    let (scheme, credential) = value.split_once(' ')?;
    ["bearer", "token"]
        .contains(&scheme.to_ascii_lowercase().as_str())
        .then(|| credential.trim().to_owned())
}

async fn mint(
    State(stand_in): State<StandIn>,
    UrlPath(installation): UrlPath<i64>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let request = format!("POST /app/installations/{installation}/access_tokens {body}");
    let names: Vec<String> = body["repositories"]
        .as_array()
        .map(|names| {
            names
                .iter()
                .filter_map(|name| name.as_str().map(ToOwned::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let mut state = stand_in.state();
    let repository = state
        .repositories
        .iter()
        .find(|(_, entry)| entry.installation == installation && names.first() == Some(&entry.name))
        .map(|(full_name, entry)| (full_name.clone(), entry.mode));
    let refuse =
        |state: &mut StandInState, status: StatusCode, message: &str, problem: Option<String>| {
            state.seen.push(Seen {
                repository: repository.as_ref().map(|(full_name, _)| full_name.clone()),
                request: request.clone(),
                status: status.as_u16(),
                rate_limited: false,
                problem,
            });
            answer(status, &json!({"message": message}))
        };
    let Some(jwt) = credential(&headers) else {
        return refuse(
            &mut state,
            StatusCode::UNAUTHORIZED,
            "A JSON web token could not be decoded",
            Some("no App JWT".to_owned()),
        );
    };
    state.jwts.push(jwt.clone());
    if jwt_issuer(&jwt).as_deref() != Some(APP_ID) {
        return refuse(
            &mut state,
            StatusCode::UNAUTHORIZED,
            "A JSON web token could not be decoded",
            Some("not a JWT of the GridOps App".to_owned()),
        );
    }
    if !state.installations.contains(&installation) {
        return refuse(&mut state, StatusCode::NOT_FOUND, "Not Found", None);
    }
    if body["permissions"] != json!({"contents": "read"}) {
        return refuse(
            &mut state,
            StatusCode::UNPROCESSABLE_ENTITY,
            "Invalid permissions",
            Some("the token must ask for contents: read alone".to_owned()),
        );
    }
    let Some((full_name, mode)) = repository.clone().filter(|_| names.len() == 1) else {
        return refuse(
            &mut state,
            StatusCode::UNPROCESSABLE_ENTITY,
            "There is at least one repository that does not exist or is not accessible to the parent installation.",
            Some("the token must name exactly one repository of this installation".to_owned()),
        );
    };
    if mode == Mode::MintRefused {
        return refuse(
            &mut state,
            StatusCode::UNPROCESSABLE_ENTITY,
            "The permissions requested are not granted to this installation.",
            None,
        );
    }
    let token = format!("ghs_standin{}", uuid::Uuid::new_v4().simple());
    state.tokens.insert(token.clone(), full_name.clone());
    state.seen.push(Seen {
        repository: Some(full_name),
        request,
        status: 201,
        rate_limited: false,
        problem: None,
    });
    let expires_at = (chrono::Utc::now() + chrono::Duration::hours(1))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    answer(
        StatusCode::CREATED,
        &json!({
            "token": token,
            "expires_at": expires_at,
            "permissions": {"contents": "read"},
            "repository_selection": "selected",
        }),
    )
}

async fn repository_metadata(
    State(stand_in): State<StandIn>,
    UrlPath((owner, repo)): UrlPath<(String, String)>,
    headers: HeaderMap,
) -> Response {
    read(&stand_in, &owner, &repo, None, &BTreeMap::new(), &headers)
}

async fn contents_root(
    State(stand_in): State<StandIn>,
    UrlPath((owner, repo)): UrlPath<(String, String)>,
    Query(query): Query<BTreeMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    read(&stand_in, &owner, &repo, Some(""), &query, &headers)
}

async fn contents(
    State(stand_in): State<StandIn>,
    UrlPath((owner, repo, path)): UrlPath<(String, String, String)>,
    Query(query): Query<BTreeMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    read(&stand_in, &owner, &repo, Some(&path), &query, &headers)
}

/// A read of `/repos/{owner}/{repo}` (`path` `None`) or of its contents.
fn read(
    stand_in: &StandIn,
    owner: &str,
    repo: &str,
    path: Option<&str>,
    query: &BTreeMap<String, String>,
    headers: &HeaderMap,
) -> Response {
    let full_name = format!("{owner}/{repo}");
    let request = match path {
        None => format!("GET /repos/{full_name}"),
        Some(path) => format!("GET /repos/{full_name}/contents/{path} {query:?}"),
    };
    let mut state = stand_in.state();
    let mut seen = Seen {
        repository: Some(full_name.clone()),
        request,
        status: 200,
        rate_limited: false,
        problem: None,
    };
    let response = 'answer: {
        if let Some(limit) = state.rate_limit {
            seen.rate_limited = true;
            break 'answer rate_limited(limit);
        }
        let Some(token) = credential(headers) else {
            seen.problem = Some("no token".to_owned());
            break 'answer answer(
                StatusCode::UNAUTHORIZED,
                &json!({"message": "Requires authentication"}),
            );
        };
        match state.tokens.get(&token) {
            None => {
                seen.problem = Some("a token the App never minted".to_owned());
                break 'answer answer(
                    StatusCode::UNAUTHORIZED,
                    &json!({"message": "Bad credentials"}),
                );
            }
            Some(minted_for) if *minted_for != full_name => {
                seen.problem = Some(format!("a token minted for {minted_for}"));
                break 'answer not_found();
            }
            Some(_) => {}
        }
        let Some(entry) = state.repositories.get(&full_name) else {
            break 'answer not_found();
        };
        match entry.mode {
            Mode::Gone => break 'answer not_found(),
            Mode::Forbidden => {
                break 'answer answer(
                    StatusCode::FORBIDDEN,
                    &json!({"message": "Resource not accessible by integration"}),
                );
            }
            Mode::Readable | Mode::MintRefused => {}
        }
        let Some(path) = path else {
            break 'answer answer(
                StatusCode::OK,
                &json!({
                    "name": entry.name,
                    "full_name": full_name,
                    "private": true,
                    "archived": false,
                    "default_branch": "main",
                    "owner": {"login": owner},
                }),
            );
        };
        if let Some(reference) = query.get("ref")
            && reference != "main"
            && reference != "refs/heads/main"
        {
            seen.problem = Some(format!("ref {reference} is not the default branch"));
            break 'answer answer(
                StatusCode::NOT_FOUND,
                &json!({"message": format!("No commit found for the ref {reference}")}),
            );
        }
        let path = path.trim_matches('/');
        if let Some(bytes) = entry.tree.get(path) {
            let raw = headers
                .get("accept")
                .and_then(|accept| accept.to_str().ok())
                .is_some_and(|accept| accept.contains("vnd.github.raw"));
            if raw {
                break 'answer (StatusCode::OK, bytes.clone()).into_response();
            }
            let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
            let wrapped = encoded
                .as_bytes()
                .chunks(60)
                .map(|chunk| String::from_utf8_lossy(chunk).into_owned())
                .collect::<Vec<_>>()
                .join("\n");
            break 'answer answer(
                StatusCode::OK,
                &json!({
                    "type": "file",
                    "encoding": "base64",
                    "size": bytes.len(),
                    "name": path.rsplit('/').next(),
                    "path": path,
                    "sha": format!("{:040x}", bytes.len()),
                    "content": format!("{wrapped}\n"),
                }),
            );
        }
        let prefix = if path.is_empty() {
            String::new()
        } else {
            format!("{path}/")
        };
        let mut entries = BTreeMap::<String, (&str, usize)>::new();
        for (file, bytes) in &entry.tree {
            let Some(rest) = file.strip_prefix(&prefix) else {
                continue;
            };
            match rest.split_once('/') {
                Some((directory, _)) => {
                    entries.entry(directory.to_owned()).or_insert(("dir", 0));
                }
                None => {
                    entries.insert(rest.to_owned(), ("file", bytes.len()));
                }
            }
        }
        if entries.is_empty() {
            break 'answer not_found();
        }
        let listing: Vec<Value> = entries
            .into_iter()
            .map(|(name, (kind, size))| {
                let child = format!("{prefix}{name}");
                json!({
                    "type": kind,
                    "name": name,
                    "path": child,
                    "size": size,
                    "sha": format!("{:040x}", size),
                    "download_url": (kind == "file")
                        .then(|| format!("https://raw.githubusercontent.test/{full_name}/main/{child}")),
                })
            })
            .collect();
        answer(StatusCode::OK, &Value::Array(listing))
    };
    seen.status = response.status().as_u16();
    state.seen.push(seen);
    response
}

async fn unexpected(State(stand_in): State<StandIn>, uri: axum::http::Uri) -> Response {
    stand_in.record(Seen {
        repository: None,
        request: format!("{uri}"),
        status: 404,
        rate_limited: false,
        problem: Some("not an endpoint the stand-in serves".to_owned()),
    });
    not_found()
}

async fn serve(stand_in: StandIn) -> Result<String> {
    let app = Router::new()
        .route(
            "/app/installations/{installation}/access_tokens",
            post(mint),
        )
        .route("/repos/{owner}/{repo}", get(repository_metadata))
        .route("/repos/{owner}/{repo}/contents", get(contents_root))
        .route("/repos/{owner}/{repo}/contents/", get(contents_root))
        .route("/repos/{owner}/{repo}/contents/{*path}", get(contents))
        .fallback(unexpected)
        .with_state(stand_in);
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
    let url = format!("http://{}", listener.local_addr()?);
    tokio::spawn(async move { axum::serve(listener, app).await });
    Ok(url)
}

/// A fixture case's repository tree.
fn fixture(case: &str) -> Result<Tree> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../testdata/cache-gate/fixtures")
        .join(case);
    let mut tree = Tree::new();
    let mut pending = vec![root.clone()];
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(&directory)? {
            let path = entry?.path();
            if path.is_dir() {
                pending.push(path);
                continue;
            }
            let relative = path
                .strip_prefix(&root)?
                .components()
                .map(|part| part.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            tree.insert(relative, fs::read(&path)?);
        }
    }
    anyhow::ensure!(!tree.is_empty(), "fixture {case} is empty");
    Ok(tree)
}

fn readme_only() -> Tree {
    [("README.md".to_owned(), b"# no workflows here\n".to_vec())]
        .into_iter()
        .collect()
}

/// A latest-scan row: (outcome, `scanned_at`, reason, `unscanned_since`).
type ScanRow = (String, i64, Option<String>, Option<i64>);

struct Harness {
    app: Reconciler,
    fleet: SeededFleet,
    github: StandIn,
    key: String,
    next_id: Mutex<i64>,
    // Last, so the folder is removed after everything that uses it is dropped.
    _temp: tempfile::TempDir,
}

impl Harness {
    /// The seeded fleet (installation `acme`), a stand-in GitHub, and, when
    /// `credential`, the `GridOps` App's id and key as runtime secrets.
    async fn new(credential: bool) -> Result<Self> {
        let directory_temp = tempfile::Builder::new()
            .prefix("gridops-cache-gate-test-")
            .tempdir()?;
        let directory = directory_temp.path().to_path_buf();
        let database = connect_database_path(&directory.join("gridops.sqlite")).await?;
        let fleet = testdata::seed_fleet(&database).await?;
        let github = StandIn::default();
        github.state().installations.insert(fleet.installation_id);
        let url = serve(github.clone()).await?;
        let config = Config::from_env()?.with_github_api_url(reqwest::Url::parse(&url)?);
        let vault = Vault::new([0; 32], b"reconciler-test".to_vec());
        let key = rsa::RsaPrivateKey::new(&mut rsa::rand_core::OsRng, 2048)?
            .to_pkcs1_pem(LineEnding::LF)?
            .to_string();
        if credential {
            for (name, value) in [("github.app_id", APP_ID), ("github.app_private_key", &key)] {
                sqlx::query("INSERT INTO runtime_secrets (key,value,updated_at) VALUES (?,?,1)")
                    .bind(name)
                    .bind(vault.seal(value)?)
                    .execute(&database)
                    .await?;
            }
        }
        sqlx::query(
            "INSERT INTO installations (id,account_id,account_login,account_type,target_type,repository_selection,created_at,updated_at)
             VALUES (?,?,'gone-org','Organization','Organization','all',1,1)",
        )
        .bind(UNINSTALLED)
        .bind(UNINSTALLED)
        .execute(&database)
        .await?;
        let app = Reconciler {
            github: GitHubClient::new(config.clone())?,
            config,
            database,
            bitbucket: BitbucketClient::new()?,
            gitlab: Arc::new(gridops_core::gitlab::fake::FakeGitLab::default()),
            vault,
            http: reqwest::Client::new(),
            pass: Arc::default(),
            tart: Arc::new(tart_lane::TartLane::new(
                Arc::default(),
                tart_lane::SLOT_WATCH_INTERVAL,
            )),
            sightings: Arc::default(),
            early: Arc::default(),
            demands: Arc::default(),
            kept_places: Arc::default(),
        };
        Ok(Self {
            app,
            fleet,
            github,
            key,
            next_id: Mutex::new(90_000),
            _temp: directory_temp,
        })
    }

    fn id(&self) -> i64 {
        let mut next = self.next_id.lock().unwrap_or_else(PoisonError::into_inner);
        *next += 1;
        *next
    }

    fn installation(&self) -> i64 {
        self.fleet.installation_id
    }

    /// Repository `acme/<name>` (or `<owner>/<name>` under `installation`),
    /// whose one job completed at `job_at`, on a `GridOps` runner (a
    /// `runners` row of the seeded pool, placed on a seeded machine) when
    /// `gridops`, else on a GitHub-hosted runner. The stand-in serves `tree`
    /// for it in `mode`. Answers the repository's id.
    async fn repository(
        &self,
        full_name: &str,
        installation: i64,
        job_at: i64,
        gridops: bool,
        tree: Tree,
        mode: Mode,
    ) -> Result<i64> {
        let (owner, name) = full_name
            .split_once('/')
            .context("a repository is owner/name")?;
        let (repository_id, run_id, job_id, github_runner_id) =
            (self.id(), self.id(), self.id(), self.id());
        let db = &self.app.database;
        let mut tx = db.begin().await?;
        sqlx::query(
            "INSERT INTO repositories (id,installation_id,owner,name,full_name,private,default_branch,html_url,last_synced_at,created_at,updated_at)
             VALUES (?,?,?,?,?,1,'main',?,1,1,1)",
        )
        .bind(repository_id)
        .bind(installation)
        .bind(owner)
        .bind(name)
        .bind(full_name)
        .bind(format!("https://github.test/{full_name}"))
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO workflow_runs (id,repository_id,workflow_name,run_number,run_attempt,event,status,conclusion,head_sha,html_url,started_at,completed_at,github_created_at,github_updated_at,created_at,updated_at)
             VALUES (?1,?2,'CI',1,1,'push','completed','success','testdata','https://github.test/run',?3,?3,?3,?3,?3,?3)",
        )
        .bind(run_id)
        .bind(repository_id)
        .bind(job_at)
        .execute(&mut *tx)
        .await?;
        let runner_name = if gridops {
            let (runner, operation, placement) = (
                uuid::Uuid::new_v4().to_string(),
                uuid::Uuid::new_v4().to_string(),
                uuid::Uuid::new_v4().to_string(),
            );
            let host = &self.fleet.hosts[0];
            let runner_name = format!("gridops-{github_runner_id}");
            sqlx::query(
                "INSERT INTO runners (id,pool_id,github_runner_id,name,status,current_job_id,last_job_id,created_at,updated_at)
                 VALUES (?,?,?,?,'deleted',NULL,NULL,?,?)",
            )
            .bind(&runner)
            .bind(&self.fleet.pool_id)
            .bind(github_runner_id)
            .bind(&runner_name)
            .bind(job_at)
            .bind(job_at)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "INSERT INTO fleet_operations (id,kind,principal_kind,principal_scope,idempotency_key,request_hash,status,created_at,updated_at)
                 VALUES (?1,'submit_workload','autoscaler','autoscaler:test',?1,'test','succeeded',?2,?2)",
            )
            .bind(&operation)
            .bind(job_at)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "INSERT INTO workload_intents (id,workload_id,generation,kind,pool_id,profile_id,target_id,expected_profile_revision,status,created_at,updated_at)
                 VALUES (?,?,1,'ci_runner',?,?,?,1,'admitted',?,?)",
            )
            .bind(&operation)
            .bind(&runner)
            .bind(&self.fleet.pool_id)
            .bind(&self.fleet.profile_id)
            .bind(&self.fleet.target_id)
            .bind(job_at)
            .bind(job_at)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "INSERT INTO workload_placements (id,intent_id,workload_id,generation,host_id,backend_id,host_epoch,profile_revision,target_id,config_snapshot_json,cpu_millis,memory_mib,disk_bytes,state,runner_id,created_at,updated_at)
                 VALUES (?,?,?,1,?,?,1,1,?,'{}',2000,4096,0,'cleaned',?,?,?)",
            )
            .bind(&placement)
            .bind(&operation)
            .bind(&runner)
            .bind(&host.id)
            .bind(&host.backend_id)
            .bind(&self.fleet.target_id)
            .bind(&runner)
            .bind(job_at)
            .bind(job_at)
            .execute(&mut *tx)
            .await?;
            runner_name
        } else {
            "GitHub Actions 2".to_owned()
        };
        sqlx::query(
            "INSERT INTO workflow_jobs (id,run_id,name,status,conclusion,runner_id,runner_name,labels,html_url,started_at,completed_at,created_at,updated_at)
             VALUES (?1,?2,'build','completed','success',?3,?4,?5,'https://github.test/job',?6,?6,?6,?6)",
        )
        .bind(job_id)
        .bind(run_id)
        .bind(github_runner_id)
        .bind(&runner_name)
        .bind(if gridops {
            r#"["self-hosted","gridops"]"#
        } else {
            r#"["ubuntu-latest"]"#
        })
        .bind(job_at)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO workflow_job_sync (job_id,run_attempt,confirmed_at,checked_at) VALUES (?,1,?,?)",
        )
        .bind(job_id)
        .bind(job_at)
        .bind(job_at)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        self.github.state().repositories.insert(
            full_name.to_owned(),
            StandInRepository {
                installation,
                name: name.to_owned(),
                tree,
                mode,
            },
        );
        Ok(repository_id)
    }

    /// A repository of installation `acme` whose job ran on a `GridOps`
    /// runner two days before `now`.
    async fn recent(&self, full_name: &str, now: i64, tree: Tree, mode: Mode) -> Result<i64> {
        self.repository(
            full_name,
            self.installation(),
            now - 2 * DAY,
            true,
            tree,
            mode,
        )
        .await
    }

    async fn scan(&self, now: i64) -> Result<ScanPass> {
        tokio::time::timeout(Duration::from_secs(60), scan_once(&self.app, now))
            .await
            .context("one scan took over a minute")?
    }

    async fn scan_row(&self, full_name: &str) -> Result<Option<ScanRow>> {
        Ok(sqlx::query_as::<_, ScanRow>(
            "SELECT s.outcome,s.scanned_at,s.reason,s.unscanned_since FROM cache_gate_scans s
               JOIN repositories repo ON repo.id=s.repository_id WHERE repo.full_name=?",
        )
        .bind(full_name)
        .fetch_optional(&self.app.database)
        .await?)
    }

    async fn stored(&self) -> Result<Vec<StoredFinding>> {
        let rows = sqlx::query_as::<
            _,
            (
                String,
                String,
                Option<String>,
                Option<i64>,
                String,
                String,
                i64,
            ),
        >(
            "SELECT repo.full_name,f.file,f.job,f.step,f.rule,f.message,f.first_seen_at
               FROM cache_gate_findings f JOIN repositories repo ON repo.id=f.repository_id
              ORDER BY repo.full_name,f.file,f.job,f.step,f.rule",
        )
        .fetch_all(&self.app.database)
        .await?;
        Ok(rows
            .into_iter()
            .map(
                |(repository, file, job, step, rule, message, first_seen_at)| StoredFinding {
                    repository,
                    file,
                    job,
                    step,
                    rule,
                    message,
                    first_seen_at,
                },
            )
            .collect())
    }

    async fn stored_of(&self, full_name: &str) -> Result<Vec<StoredFinding>> {
        Ok(self
            .stored()
            .await?
            .into_iter()
            .filter(|finding| finding.repository == full_name)
            .collect())
    }

    async fn unscanned(&self) -> Result<Vec<Unscanned>> {
        let rows = sqlx::query_as::<_, (String, Option<String>, Option<i64>)>(
            "SELECT repo.full_name,s.reason,s.unscanned_since FROM cache_gate_scans s
               JOIN repositories repo ON repo.id=s.repository_id
              WHERE s.outcome='unscanned' ORDER BY repo.full_name",
        )
        .fetch_all(&self.app.database)
        .await?;
        rows.into_iter()
            .map(|(repository, reason, since)| {
                Ok(Unscanned {
                    reason: reason.with_context(|| {
                        format!("{repository}: an unscanned row with no reason")
                    })?,
                    since: since.with_context(|| {
                        format!("{repository}: an unscanned row with no unscanned_since")
                    })?,
                    repository,
                })
            })
            .collect()
    }

    /// The concerns the latest-scan tables map to.
    async fn concerns(&self) -> Result<Vec<Concern>> {
        Ok(concerns(&self.stored().await?, &self.unscanned().await?))
    }

    /// Everything the scan stored, as text.
    async fn stored_text(&self) -> Result<String> {
        let scans = sqlx::query_as::<_, (i64, i64, String, Option<String>, Option<i64>)>(
            "SELECT repository_id,scanned_at,outcome,reason,unscanned_since FROM cache_gate_scans",
        )
        .fetch_all(&self.app.database)
        .await?;
        Ok(format!("{scans:?} {:?}", self.stored().await?))
    }

    fn assert_no_problems(&self) {
        let problems = self.github.problems();
        assert!(
            problems.is_empty(),
            "the stand-in GitHub turned requests down:\n{}\nall requests:\n{}",
            problems.join("\n"),
            self.github.describe()
        );
    }

    async fn finish(self) -> Result<()> {
        self.app.database.close().await;
        Ok(())
    }
}

/// What `scan_once` logged from `gridops_*` at `level` and above, one line
/// per event.
#[derive(Clone, Default)]
struct Logged(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Logged {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Logged {
    fn lines(&self) -> Vec<String> {
        String::from_utf8_lossy(&self.0.lock().unwrap_or_else(PoisonError::into_inner))
            .lines()
            .map(ToOwned::to_owned)
            .collect()
    }
}

async fn logged_scan(
    harness: &Harness,
    now: i64,
    level: tracing::Level,
) -> Result<(ScanPass, Vec<String>)> {
    // As `tart_outage_tests::logged_pass`: a global subscriber that lives for
    // the run keeps the callsites enabled while scoped ones come and go.
    static ALWAYS_ON: std::sync::Once = std::sync::Once::new();
    ALWAYS_ON.call_once(|| {
        let _ = tracing::subscriber::set_global_default(
            tracing_subscriber::fmt()
                .with_max_level(tracing::Level::INFO)
                .with_writer(std::io::sink)
                .finish(),
        );
    });
    let logged = Logged::default();
    let writer = logged.clone();
    let subscriber = tracing_subscriber::registry()
        .with(
            tracing_subscriber::fmt::layer()
                .with_ansi(false)
                .with_writer(move || writer.clone()),
        )
        .with(
            tracing_subscriber::filter::Targets::new()
                .with_target("gridops_reconciler", level)
                .with_target("gridops_core", level),
        );
    let pass = tokio::time::timeout(
        Duration::from_secs(60),
        scan_once(&harness.app, now).with_subscriber(subscriber),
    )
    .await
    .context("one scan took over a minute")??;
    Ok((pass, logged.lines()))
}

fn keys(concerns: &[Concern]) -> BTreeSet<String> {
    concerns.iter().map(|concern| concern.key.clone()).collect()
}

/// Brief, Tests "Scan" (amended): with the stand-in serving
/// `bad-ungated-cache` for A and `good-gated-setup-node` for B, one scan
/// stores A's finding (with the checker's message and its first sighting),
/// which maps to A's concern, and stores B as scanned with none. A
/// repository with no `.github` at all is scanned clean, not "could not
/// scan". Only repositories with a job on a `GridOps` runner in the last 30
/// days are read: one whose jobs ran on GitHub-hosted runners, and the
/// seeded `acme/app` with no jobs, are never asked about. No token, JWT or
/// key line reaches a stored row or the log.
#[tokio::test]
async fn a_scan_stores_a_finding_that_maps_to_a_concern_and_a_clean_repository_has_none()
-> Result<()> {
    let harness = Harness::new(true).await?;
    let now = now_millis();
    let bad = fixture("bad-ungated-cache")?;
    harness
        .recent("acme/a", now, bad.clone(), Mode::Readable)
        .await?;
    harness
        .recent(
            "acme/b",
            now,
            fixture("good-gated-setup-node")?,
            Mode::Readable,
        )
        .await?;
    harness
        .recent("acme/plain", now, readme_only(), Mode::Readable)
        .await?;
    harness
        .repository(
            "acme/hosted",
            harness.installation(),
            now - 2 * DAY,
            false,
            fixture("bad-ungated-cache")?,
            Mode::Readable,
        )
        .await?;

    let (pass, logged) = logged_scan(&harness, now, tracing::Level::TRACE).await?;

    assert!(matches!(pass, ScanPass::Finished), "{pass:?}");
    harness.assert_no_problems();
    let touched = harness.github.touched();
    assert_eq!(
        touched,
        ["acme/a", "acme/b", "acme/plain"]
            .into_iter()
            .map(ToOwned::to_owned)
            .collect::<BTreeSet<_>>(),
        "only the repositories with a job on a GridOps runner in the last 30 days are scanned:\n{}",
        harness.github.describe()
    );

    let checked: Vec<(String, Vec<u8>)> = bad.into_iter().collect();
    let expected_message = check(&checked)
        .findings
        .first()
        .map(|finding| finding.message.clone())
        .context("the checker finds bad-ungated-cache's CG1")?;
    let a = harness.stored_of("acme/a").await?;
    assert_eq!(
        a,
        [StoredFinding {
            repository: "acme/a".to_owned(),
            file: ".github/workflows/ci.yml".to_owned(),
            job: Some("build".to_owned()),
            step: Some(1),
            rule: "CG1".to_owned(),
            message: expected_message,
            first_seen_at: now,
        }]
    );
    for repository in ["acme/a", "acme/b", "acme/plain"] {
        let row = harness.scan_row(repository).await?;
        assert_eq!(
            row,
            Some(("scanned".to_owned(), now, None, None)),
            "{repository} is scanned at the pass's time"
        );
    }
    assert!(harness.stored_of("acme/b").await?.is_empty());
    assert!(harness.stored_of("acme/plain").await?.is_empty());
    for repository in ["acme/hosted", "acme/app"] {
        assert_eq!(harness.scan_row(repository).await?, None, "{repository}");
    }

    let concerns = harness.concerns().await?;
    assert_eq!(
        keys(&concerns),
        BTreeSet::from(["cache-gate:acme/a:.github/workflows/ci.yml:build:1:CG1".to_owned()]),
        "{concerns:#?}"
    );

    let stored = harness.stored_text().await?;
    let pem: Vec<&str> = harness
        .key
        .lines()
        .filter(|line| !line.starts_with("-----"))
        .take(3)
        .collect();
    let secrets = harness.github.secrets();
    assert!(!secrets.is_empty(), "the scan minted tokens");
    for secret in secrets.iter().map(String::as_str).chain(pem) {
        assert!(
            !stored.contains(secret),
            "a token, JWT or key line was stored"
        );
        assert!(
            !logged.iter().any(|line| line.contains(secret)),
            "a token, JWT or key line was logged"
        );
    }
    harness.finish().await
}

/// Brief, Required 3 "A concern clears when a later scan no longer finds it"
/// and (d) "`since`: the first sighting, kept across scans while the finding
/// persists" (A's warning 2). A second scan a day later keeps A's
/// `first_seen_at`; once A is fixed, the next scan leaves no finding row and
/// no concern.
#[tokio::test]
async fn a_finding_keeps_its_first_sighting_and_clears_once_fixed() -> Result<()> {
    let harness = Harness::new(true).await?;
    let first = now_millis();
    harness
        .recent(
            "acme/a",
            first,
            fixture("bad-ungated-cache")?,
            Mode::Readable,
        )
        .await?;

    harness.scan(first).await?;
    let second = first + DAY;
    let pass = harness.scan(second).await?;
    assert!(matches!(pass, ScanPass::Finished), "{pass:?}");
    harness.assert_no_problems();
    let kept = harness.stored_of("acme/a").await?;
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert_eq!(kept[0].first_seen_at, first, "the first sighting is kept");
    assert_eq!(
        harness.scan_row("acme/a").await?.map(|row| row.1),
        Some(second),
        "scanned_at moves with each scan"
    );
    let concerns = harness.concerns().await?;
    assert_eq!(concerns.len(), 1, "{concerns:#?}");
    assert_eq!(concerns[0].since, Some(first));

    harness
        .github
        .set_tree("acme/a", fixture("good-gated-setup-node")?);
    let third = second + DAY;
    harness.scan(third).await?;
    assert!(
        harness.stored_of("acme/a").await?.is_empty(),
        "the fixed finding's row is gone"
    );
    assert_eq!(
        harness.scan_row("acme/a").await?,
        Some(("scanned".to_owned(), third, None, None))
    );
    let concerns = harness.concerns().await?;
    assert!(concerns.is_empty(), "{concerns:#?}");
    harness.finish().await
}

/// Amended brief, (d) "`since`: the first sighting, kept across scans while
/// the finding persists". A day GitHub would not answer is not a fix: a scan
/// that could not read a repository keeps its last findings and their
/// `first_seen_at` (both the finding's concern and the could-not-scan concern
/// are live), and when it is read again and still bad, the finding's first
/// sighting is still the first scan's.
#[tokio::test]
async fn a_could_not_scan_day_keeps_the_last_findings_and_their_first_sighting() -> Result<()> {
    let harness = Harness::new(true).await?;
    let first = now_millis();
    harness
        .recent(
            "acme/a",
            first,
            fixture("bad-ungated-cache")?,
            Mode::Readable,
        )
        .await?;
    let finding = "cache-gate:acme/a:.github/workflows/ci.yml:build:1:CG1";
    let unscanned = "cache-gate-unscanned:acme/a";

    harness.scan(first).await?;
    let found = harness.stored_of("acme/a").await?;
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].first_seen_at, first);

    harness.github.set_mode("acme/a", Mode::Gone);
    let second = first + DAY;
    harness.scan(second).await?;
    let row = harness.scan_row("acme/a").await?;
    assert_eq!(
        row.as_ref().map(|row| (row.0.as_str(), row.3)),
        Some(("unscanned", Some(second))),
        "{row:?}"
    );
    let kept = harness.stored_of("acme/a").await?;
    assert_eq!(
        kept.iter()
            .map(|finding| finding.first_seen_at)
            .collect::<Vec<_>>(),
        [first],
        "the finding survives a day it could not be read, with its first sighting: {kept:?}"
    );
    let concerns = harness.concerns().await?;
    assert_eq!(
        keys(&concerns),
        BTreeSet::from([finding.to_owned(), unscanned.to_owned()]),
        "{concerns:#?}"
    );

    harness.github.set_mode("acme/a", Mode::Readable);
    let third = second + DAY;
    harness.scan(third).await?;
    assert_eq!(
        harness.scan_row("acme/a").await?.map(|row| row.0),
        Some("scanned".to_owned())
    );
    let again = harness.stored_of("acme/a").await?;
    assert_eq!(
        again
            .iter()
            .map(|finding| finding.first_seen_at)
            .collect::<Vec<_>>(),
        [first],
        "read again and still bad, the first sighting is still the first scan's: {again:?}"
    );
    let concerns = harness.concerns().await?;
    assert_eq!(
        keys(&concerns),
        BTreeSet::from([finding.to_owned()]),
        "{concerns:#?}"
    );
    assert_eq!(concerns[0].since, Some(first));
    harness.finish().await
}

/// Brief, "Concern seam" (a): "The same pass deletes repositories that have
/// left the 30-day set." A repository whose last `GridOps` job is 40 days old
/// loses its rows, and is not read.
#[tokio::test]
async fn a_repository_that_left_the_30_day_set_loses_its_rows() -> Result<()> {
    let harness = Harness::new(true).await?;
    let now = now_millis();
    let stale = harness
        .repository(
            "acme/stale",
            harness.installation(),
            now - 40 * DAY,
            true,
            fixture("bad-ungated-cache")?,
            Mode::Readable,
        )
        .await?;
    harness
        .recent(
            "acme/b",
            now,
            fixture("good-gated-setup-node")?,
            Mode::Readable,
        )
        .await?;
    let earlier = now - 20 * DAY;
    sqlx::query(
        "INSERT INTO cache_gate_scans (repository_id,scanned_at,outcome) VALUES (?,?,'scanned')",
    )
    .bind(stale)
    .bind(earlier)
    .execute(&harness.app.database)
    .await?;
    sqlx::query(
        "INSERT INTO cache_gate_findings (repository_id,file,job,step,rule,message,first_seen_at)
         VALUES (?,'.github/workflows/ci.yml','build',1,'CG1','an old finding',?)",
    )
    .bind(stale)
    .bind(earlier)
    .execute(&harness.app.database)
    .await?;

    let pass = harness.scan(now).await?;

    assert!(matches!(pass, ScanPass::Finished), "{pass:?}");
    assert_eq!(harness.scan_row("acme/stale").await?, None);
    assert!(harness.stored_of("acme/stale").await?.is_empty());
    assert!(
        !harness.github.touched().contains("acme/stale"),
        "{}",
        harness.github.describe()
    );
    assert!(harness.scan_row("acme/b").await?.is_some());
    harness.finish().await
}

/// Brief, Required 1 and A's warning 3 (adopted): an unparsable workflow is
/// a `parse-error` row (no job or step, the parser's message) that maps to
/// its own concern; the repository is still scanned and its other files'
/// findings are stored.
#[tokio::test]
async fn an_unparsable_workflow_is_a_parse_error_row_and_the_rest_is_still_checked() -> Result<()> {
    let harness = Harness::new(true).await?;
    let now = now_millis();
    let mut tree = fixture("bad-ungated-cache")?;
    tree.insert(
        ".github/workflows/broken.yml".to_owned(),
        b"on: push\njobs:\n  build:\n    steps: [\n      - uses: actions/setup-node@v4\n".to_vec(),
    );
    harness.recent("acme/p", now, tree, Mode::Readable).await?;

    let pass = harness.scan(now).await?;

    assert!(matches!(pass, ScanPass::Finished), "{pass:?}");
    harness.assert_no_problems();
    assert_eq!(
        harness.scan_row("acme/p").await?.map(|row| row.0),
        Some("scanned".to_owned())
    );
    let stored = harness.stored_of("acme/p").await?;
    let summary: Vec<(&str, &str, Option<&str>, Option<i64>)> = stored
        .iter()
        .map(|finding| {
            (
                finding.file.as_str(),
                finding.rule.as_str(),
                finding.job.as_deref(),
                finding.step,
            )
        })
        .collect();
    assert_eq!(
        summary,
        [
            (".github/workflows/broken.yml", "parse-error", None, None),
            (".github/workflows/ci.yml", "CG1", Some("build"), Some(1)),
        ]
    );
    assert!(!stored[0].message.trim().is_empty(), "the parser's message");
    assert_eq!(
        keys(&harness.concerns().await?),
        BTreeSet::from([
            "cache-gate-parse-error:acme/p:.github/workflows/broken.yml".to_owned(),
            "cache-gate:acme/p:.github/workflows/ci.yml:build:1:CG1".to_owned(),
        ])
    );
    harness.finish().await
}

/// Brief, Required 3 and Tests "Scan" (amended): "a 404, refused mint ...
/// gives a could-not-scan row", never a pass. A repository that answers 404,
/// one whose token the App refuses, one under an installation the App is not
/// on, and one answering a plain 403 (with rate limit to spare, so not a
/// rate limit) are each "could not scan" with a reason, while the pass goes
/// on and scans B. A later scan that still can't read them keeps
/// `unscanned_since`; once one is readable, its row is scanned and its
/// concern is gone.
#[tokio::test]
async fn an_unreadable_repository_is_could_not_scan_never_a_pass() -> Result<()> {
    let harness = Harness::new(true).await?;
    let first = now_millis();
    harness
        .recent(
            "acme/gone",
            first,
            fixture("bad-ungated-cache")?,
            Mode::Gone,
        )
        .await?;
    harness
        .recent(
            "acme/refused",
            first,
            fixture("bad-ungated-cache")?,
            Mode::MintRefused,
        )
        .await?;
    harness
        .recent(
            "acme/forbidden",
            first,
            fixture("bad-ungated-cache")?,
            Mode::Forbidden,
        )
        .await?;
    harness
        .repository(
            "gone-org/c",
            UNINSTALLED,
            first - 2 * DAY,
            true,
            fixture("bad-ungated-cache")?,
            Mode::Readable,
        )
        .await?;
    harness
        .recent(
            "acme/b",
            first,
            fixture("good-gated-setup-node")?,
            Mode::Readable,
        )
        .await?;
    let unreadable = ["acme/forbidden", "acme/gone", "acme/refused", "gone-org/c"];

    let pass = harness.scan(first).await?;

    assert!(
        matches!(pass, ScanPass::Finished),
        "a 404 or 403 is not a rate limit: {pass:?}\n{}",
        harness.github.describe()
    );
    for repository in unreadable {
        let row = harness
            .scan_row(repository)
            .await?
            .with_context(|| format!("{repository} has no scan row"))?;
        assert_eq!(row.0, "unscanned", "{repository}: {row:?}");
        assert_eq!(row.3, Some(first), "{repository}: {row:?}");
        assert!(
            row.2
                .as_deref()
                .is_some_and(|reason| !reason.trim().is_empty()),
            "{repository} says why it could not be scanned: {row:?}"
        );
        assert!(
            harness.stored_of(repository).await?.is_empty(),
            "{repository} is not a pass and has no findings"
        );
    }
    assert_eq!(
        harness.scan_row("acme/b").await?.map(|row| row.0),
        Some("scanned".to_owned())
    );
    let concerns = harness.concerns().await?;
    let expected: BTreeSet<String> = unreadable
        .iter()
        .map(|repository| format!("cache-gate-unscanned:{repository}"))
        .collect();
    assert_eq!(keys(&concerns), expected, "{concerns:#?}");

    let second = first + DAY;
    harness.scan(second).await?;
    let row = harness.scan_row("acme/gone").await?;
    assert_eq!(
        row.as_ref().map(|row| (row.0.as_str(), row.1, row.3)),
        Some(("unscanned", second, Some(first))),
        "unscanned_since is kept while it still can't be read: {row:?}"
    );

    harness.github.set_mode("acme/gone", Mode::Readable);
    harness
        .github
        .set_tree("acme/gone", fixture("good-gated-setup-node")?);
    let third = second + DAY;
    harness.scan(third).await?;
    assert_eq!(
        harness.scan_row("acme/gone").await?,
        Some(("scanned".to_owned(), third, None, None))
    );
    assert!(
        !keys(&harness.concerns().await?).contains("cache-gate-unscanned:acme/gone"),
        "its could-not-scan concern cleared"
    );
    harness.finish().await
}

/// Brief, Required 2 "stop on a rate-limit response and resume next day",
/// and Tests "Scan" (amended): a rate limit gives a could-not-scan row.
/// For GitHub's primary limit (403, `x-ratelimit-remaining: 0`) and a
/// secondary one (429, `retry-after`): the pass reports `RateLimited`, every
/// repository that got the limit is "could not scan" with a reason naming
/// the rate limit, and no repository is started after the first limited
/// answer.
#[tokio::test]
async fn a_rate_limit_stops_the_pass_and_is_could_not_scan() -> Result<()> {
    for limit in [RateLimit::Primary, RateLimit::Secondary] {
        let harness = Harness::new(true).await?;
        let now = now_millis();
        for name in ["acme/r1", "acme/r2", "acme/r3", "acme/r4"] {
            harness
                .recent(name, now, fixture("bad-ungated-cache")?, Mode::Readable)
                .await?;
        }
        harness.github.state().rate_limit = Some(limit);

        let pass = harness.scan(now).await?;

        assert!(
            matches!(pass, ScanPass::RateLimited),
            "{limit:?}: {pass:?}\n{}",
            harness.github.describe()
        );
        assert_eq!(
            harness.github.started_after_rate_limit(),
            Vec::<String>::new(),
            "{limit:?}: repositories started after the rate limit:\n{}",
            harness.github.describe()
        );
        let limited: BTreeSet<String> = harness
            .github
            .seen()
            .into_iter()
            .filter(|seen| seen.rate_limited)
            .filter_map(|seen| seen.repository)
            .collect();
        assert!(!limited.is_empty(), "{limit:?}: no read was attempted");
        for repository in &limited {
            let row = harness.scan_row(repository).await?;
            assert!(
                row.as_ref().is_some_and(|row| row.0 == "unscanned"
                    && row
                        .2
                        .as_deref()
                        .is_some_and(|reason| reason.to_lowercase().contains("rate limit"))),
                "{limit:?}: {repository} is could-not-scan for the rate limit: {row:?}"
            );
            assert!(harness.stored_of(repository).await?.is_empty());
        }
        harness.finish().await?;
    }
    Ok(())
}

/// Brief, amended Settings test: with no `GridOps` App credential (neither
/// runtime secret nor `Config`), the scan is off: it logs one line saying
/// so, asks GitHub nothing and writes nothing. It is not an error.
#[tokio::test]
async fn with_no_github_app_credential_the_scan_is_off_with_one_log_line() -> Result<()> {
    let harness = Harness::new(false).await?;
    anyhow::ensure!(
        harness.app.config.github_app_id().is_none()
            && harness.app.config.github_app_private_key().is_none(),
        "this test needs GITHUB_APP_ID and GITHUB_APP_PRIVATE_KEY unset"
    );
    let now = now_millis();
    harness
        .recent("acme/a", now, fixture("bad-ungated-cache")?, Mode::Readable)
        .await?;

    let (pass, logged) = logged_scan(&harness, now, tracing::Level::INFO).await?;

    assert!(matches!(pass, ScanPass::Off), "{pass:?}");
    assert_eq!(logged.len(), 1, "one log line: {logged:#?}");
    let line = logged[0].to_lowercase();
    assert!(
        line.contains("cache-gate") || line.contains("cache gate"),
        "the line names the cache-gate scan: {line}"
    );
    assert!(
        harness.github.seen().is_empty(),
        "{}",
        harness.github.describe()
    );
    assert_eq!(harness.scan_row("acme/a").await?, None);
    assert!(harness.stored().await?.is_empty());
    harness.finish().await
}
