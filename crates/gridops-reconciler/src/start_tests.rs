//! Runner starts as the reconciler runs them (#95 phase 2, #104): Tart starts
//! beside the pass, and a freed macOS VM slot handed to the head of the line
//! at once. Through a stand-in runner manager and GitHub, and the real
//! database.

use super::*;
use gridops_core::{connect_database_path, gitlab::fake::FakeGitLab};
use rsa::pkcs1::{EncodeRsaPrivateKey as _, LineEnding};
use std::sync::{
    Mutex, PoisonError,
    atomic::{AtomicBool, AtomicU64},
};
use tokio::sync::Semaphore;

/// What the stand-in manager was asked and how it answers.
pub(crate) struct ManagerLog {
    /// Admissions asked for: pool, provider and the pass identifier sent.
    admissions: Mutex<Vec<(String, String, i64)>>,
    /// Runner starts asked for: pool and provider.
    starts: Mutex<Vec<(String, String)>>,
    /// The runners it started, as `GET /v1/runners` lists them.
    pub(crate) running: Mutex<Vec<Value>>,
    /// Refuse Tart admissions for want of a VM slot.
    pub(crate) refuse_tart: AtomicBool,
    /// A runner of `GridOps`'s own that holds the Mac's last VM slot, by its
    /// container ID: until its removal is asked for, Tart admissions are
    /// refused and no slot is free.
    pub(crate) slot_held_by: Mutex<Option<String>>,
    /// Refuse Docker admissions for want of room on the host.
    pub(crate) refuse_docker: AtomicBool,
    /// A Tart start waits for a permit here, so a test decides when it ends.
    pub(crate) tart_gate: Semaphore,
    /// A Tart start that ends fails.
    tart_fails: AtomicBool,
    /// The slots in use and free, as `GET /v1/vm-slots` reports them. While
    /// `refuse_tart` is set it reports all of them taken, as admission does.
    slots_in_use: AtomicU64,
    slots_free: AtomicU64,
    /// The Tart agent is out of reach, as the real manager reports it: the
    /// runner list leaves Tart's runners out and names `tart` under
    /// `unavailableProviders`, and whatever must reach the agent (a Tart
    /// admission, start or removal) answers `503 tart_agent_unavailable`.
    pub(crate) tart_down: AtomicBool,
    /// Runner removals asked for (`DELETE /v1/runners/{id}`): the IDs.
    pub(crate) removed: Mutex<Vec<String>>,
    /// The query string of every runner list asked for (`GET /v1/runners`),
    /// empty when there was none.
    pub(crate) list_queries: Mutex<Vec<String>>,
    /// How the manager says the Tart agent failed while `tart_down`: the
    /// entry under `providerErrors.tart` of a partial list.
    pub(crate) tart_down_error: Mutex<Value>,
    /// A Docker start fails (`500 docker_error`) without leaving a container.
    pub(crate) docker_fails: AtomicBool,
    /// A Tart start that ends answers `503 tart_agent_unavailable`, as the
    /// manager does whenever the connection to the agent drops, while the
    /// agent goes on answering the runner list: it crashed on the start, it
    /// is not away (round 3 of PR #123, finding 2).
    pub(crate) tart_start_drops: AtomicBool,
    /// Refuse Tart admissions because the disk is full: for another reason than
    /// a lack of slots or budget (#432).
    pub(crate) tart_disk_full: AtomicBool,
    /// The agent answers the runner list, but a Tart admission is refused with
    /// this body (`503`): the Mac was too slow over its health (#483).
    pub(crate) tart_admission_error: Mutex<Option<Value>>,
    /// The body of every runner start asked for (`POST /v1/runners`), in order.
    pub(crate) bodies: Mutex<Vec<Value>>,
    /// Runner removals (`DELETE /v1/runners/{id}`) fail with `500`.
    pub(crate) removal_fails: AtomicBool,
    /// Every request the routes above do not handle, as `METHOD /path`:
    /// capacity lease releases among them.
    pub(crate) other_requests: Mutex<Vec<String>>,
    /// While set, an admission is answered only once as many are being asked
    /// for as the barrier counts (or after two seconds), so that many passes
    /// are between their decision and their runner's row at once (#409).
    pub(crate) admissions_meet: Mutex<Option<Arc<tokio::sync::Barrier>>>,
    /// While set, Tart admissions are decided as the real manager does, by one
    /// line for the Mac's slots (#432), and not by `refuse_tart`.
    pub(crate) mac_line: Mutex<Option<MacLine>>,
}

/// The Mac's VM slots and the line for them, by the rules of the manager's
/// `vm_slots`: a pool that misses a whole pass leaves the line, and a slot goes to
/// the pool that has waited longest.
pub(crate) struct MacLine {
    free: usize,
    /// `GridOps`'s own budget on the Mac has no room, whatever slots are free.
    pub(crate) budget_full: bool,
    round: u64,
    last_pass: Option<i64>,
    waiters: Vec<(String, u64)>,
    /// The admissions not used yet: lease and pool.
    leases: Vec<(String, String)>,
    returned: Vec<String>,
}

impl MacLine {
    pub(crate) fn new(free: usize) -> Self {
        Self {
            free,
            budget_full: false,
            round: 0,
            last_pass: None,
            waiters: Vec::new(),
            leases: Vec::new(),
            returned: Vec::new(),
        }
    }

    /// A VM ended.
    pub(crate) fn freed(&mut self) {
        self.free += 1;
    }

    /// How many admissions `pool` gave back without starting a VM.
    pub(crate) fn returned(&self, pool: &str) -> usize {
        self.returned.iter().filter(|gave| *gave == pool).count()
    }

    /// The pools in line, first to last.
    pub(crate) fn pools(&self) -> Vec<String> {
        self.waiters.iter().map(|(pool, _)| pool.clone()).collect()
    }

    /// The lease `pool` gets for a slot, or `None`: it waits.
    fn ask(&mut self, pool: &str, pass: i64) -> Option<String> {
        if self.last_pass != Some(pass) {
            self.last_pass = Some(pass);
            self.round += 1;
        }
        let round = self.round;
        self.waiters.retain(|(_, asked)| round - asked < 2);
        let at = self
            .waiters
            .iter()
            .position(|(waits, _)| waits == pool)
            .unwrap_or_else(|| {
                self.waiters.push((pool.to_owned(), round));
                self.waiters.len() - 1
            });
        self.waiters[at].1 = round;
        if self.budget_full || at >= self.free {
            return None;
        }
        self.waiters.remove(at);
        self.free -= 1;
        let lease = uuid::Uuid::new_v4().to_string();
        self.leases.push((lease.clone(), pool.to_owned()));
        Some(lease)
    }

    /// A VM starts with one of `pool`'s admissions.
    fn used(&mut self, pool: &str) {
        if let Some(at) = self.leases.iter().position(|(_, of)| of == pool) {
            self.leases.remove(at);
        }
    }

    fn gave_back(&mut self, lease: &str) {
        if let Some(at) = self.leases.iter().position(|(id, _)| id == lease) {
            self.returned.push(self.leases.remove(at).1);
            self.free += 1;
        }
    }
}

impl Default for ManagerLog {
    fn default() -> Self {
        Self {
            admissions: Mutex::default(),
            starts: Mutex::default(),
            running: Mutex::default(),
            refuse_tart: AtomicBool::default(),
            slot_held_by: Mutex::default(),
            refuse_docker: AtomicBool::default(),
            tart_gate: Semaphore::new(0),
            tart_fails: AtomicBool::default(),
            slots_in_use: AtomicU64::default(),
            slots_free: AtomicU64::new(2),
            tart_down: AtomicBool::default(),
            removed: Mutex::default(),
            list_queries: Mutex::default(),
            tart_down_error: Mutex::new(tart_unreachable()),
            docker_fails: AtomicBool::default(),
            tart_start_drops: AtomicBool::default(),
            tart_disk_full: AtomicBool::default(),
            tart_admission_error: Mutex::default(),
            bodies: Mutex::default(),
            removal_fails: AtomicBool::default(),
            other_requests: Mutex::default(),
            admissions_meet: Mutex::default(),
            mac_line: Mutex::default(),
        }
    }
}

impl ManagerLog {
    pub(crate) fn admissions(&self, provider: &str) -> Vec<(String, i64)> {
        self.admissions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter(|(_, asked, _)| asked == provider)
            .map(|(pool, _, pass)| (pool.clone(), *pass))
            .collect()
    }

    pub(crate) fn starts(&self, provider: &str) -> Vec<String> {
        self.starts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter(|(_, asked)| asked == provider)
            .map(|(pool, _)| pool.clone())
            .collect()
    }

    pub(crate) fn removed(&self) -> Vec<String> {
        self.removed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Whether `refuse_tart` is set, or a runner still holds the last slot.
    fn every_slot_taken(&self) -> bool {
        let held = self
            .slot_held_by
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        self.refuse_tart.load(Ordering::SeqCst)
            || held.is_some_and(|holder| !self.removed().contains(&holder))
    }

    pub(crate) fn list_queries(&self) -> Vec<String> {
        self.list_queries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub(crate) fn bodies(&self) -> Vec<Value> {
        self.bodies
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub(crate) fn other_requests(&self) -> Vec<String> {
        self.other_requests
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// The runner `runner_id` started has exited, as the manager lists an
    /// exited runner: `state: "exited"`, with the `exitReason` the GitLab
    /// runner script's exit status maps to (`GITLAB_EXIT_REASONS`), when the
    /// manager reports one (#147 / #142). Answers whether it was listed.
    pub(crate) fn exit(&self, runner_id: &str, exit_reason: Option<&str>) -> bool {
        let mut running = self
            .running
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut found = false;
        for runner in running
            .iter_mut()
            .filter(|runner| runner["labels"]["io.gridops.runner-id"] == runner_id)
        {
            runner["state"] = json!("exited");
            if let Some(reason) = exit_reason {
                runner["exitReason"] = json!(reason);
            }
            found = true;
        }
        found
    }
}

/// Whether a runner list request opts in to a partial list: one that
/// answers with the runners it could see and names the providers it could
/// not ask, instead of failing whole. A caller from before #122 does not ask,
/// and treats every runner missing from a list as gone, so the manager
/// gives it the old answer: the whole list fails while a provider is down.
pub(crate) fn asks_for_partial_list(query: Option<&str>) -> bool {
    query
        .unwrap_or_default()
        .split('&')
        .any(|pair| pair == "partial=true")
}

/// How the manager names a Tart agent it could not reach at all: the
/// connection was refused or timed out, or the answer was cut off.
pub(crate) fn tart_unreachable() -> Value {
    json!({
        "kind": "unreachable",
        "message": "Tart agent is unavailable: error sending request for url (http://192.0.2.10:8787/v1/runners): connection timed out",
    })
}

/// What the real manager answers for a request that had to reach the Tart
/// agent while it is out of reach.
fn tart_agent_unavailable() -> (axum::http::StatusCode, axum::Json<Value>) {
    (
        axum::http::StatusCode::SERVICE_UNAVAILABLE,
        axum::Json(json!({
            "code": "tart_agent_unavailable",
            "error": "Tart agent is unavailable: error sending request for url (http://192.0.2.10:8787/v1/runners)",
        })),
    )
}

async fn fake_manager() -> Result<(String, Arc<ManagerLog>)> {
    use axum::{
        Json, Router,
        extract::{Path, RawQuery},
        http::StatusCode as Status,
        response::IntoResponse as _,
        routing::{delete, get, post, put},
    };
    let log = Arc::new(ManagerLog::default());
    let removals = Arc::clone(&log);
    let admissions = Arc::clone(&log);
    let starts = Arc::clone(&log);
    let listing = Arc::clone(&log);
    let slots = Arc::clone(&log);
    let others = Arc::clone(&log);
    let app = Router::new()
        .route("/v1/policy", put(|| async { Json(json!({})) }))
        .route(
            "/v1/runners",
            get(move |RawQuery(query): RawQuery| {
                let log = Arc::clone(&listing);
                async move {
                    let tart_down = log.tart_down.load(Ordering::SeqCst);
                    log.list_queries
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push(query.clone().unwrap_or_default());
                    // The old answer, for a caller that did not opt in.
                    if tart_down && !asks_for_partial_list(query.as_deref()) {
                        return tart_agent_unavailable().into_response();
                    }
                    let running = log
                        .running
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .iter()
                        .filter(|runner| !(tart_down && runner["provider"] == "tart"))
                        .cloned()
                        .collect::<Vec<_>>();
                    let unavailable: &[&str] = if tart_down { &["tart"] } else { &[] };
                    let errors = if tart_down {
                        json!({ "tart": log.tart_down_error.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone() })
                    } else {
                        json!({})
                    };
                    Json(json!({
                        "runners": running,
                        "unavailableProviders": unavailable,
                        "providerErrors": errors,
                    }))
                    .into_response()
                }
            })
            .post(move |Json(body): Json<Value>| {
                let log = Arc::clone(&starts);
                async move {
                    let provider = body["provider"].as_str().unwrap_or_default().to_owned();
                    let runner_id = body["runnerId"].as_str().unwrap_or_default().to_owned();
                    log.bodies
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push(body.clone());
                    log.starts
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push((
                            body["poolId"].as_str().unwrap_or_default().to_owned(),
                            provider.clone(),
                        ));
                    if provider == "tart"
                        && let Some(line) = log
                            .mac_line
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .as_mut()
                    {
                        line.used(body["poolId"].as_str().unwrap_or_default());
                    }
                    if provider == "docker" && log.docker_fails.load(Ordering::SeqCst) {
                        return (
                            Status::INTERNAL_SERVER_ERROR,
                            Json(json!({
                                "code": "docker_error",
                                "error": "Docker could not create the runner container",
                            })),
                        );
                    }
                    if provider == "tart" {
                        if log.tart_down.load(Ordering::SeqCst) {
                            return tart_agent_unavailable();
                        }
                        if let Ok(permit) = log.tart_gate.acquire().await {
                            permit.forget();
                        }
                        // The Mac went to sleep while the start waited, or
                        // the agent dropped the connection on this start.
                        if log.tart_down.load(Ordering::SeqCst)
                            || log.tart_start_drops.load(Ordering::SeqCst)
                        {
                            return tart_agent_unavailable();
                        }
                        if log.tart_fails.load(Ordering::SeqCst) {
                            return (
                                Status::BAD_GATEWAY,
                                Json(json!({
                                    "code": "tart_agent_error",
                                    "error": "the Tart agent could not clone the base VM",
                                })),
                            );
                        }
                    }
                    let id = format!("ctr-{runner_id}");
                    log.running
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push(json!({
                            "id": id, "state": "running", "provider": provider,
                            "labels": { "io.gridops.managed": "true", "io.gridops.runner-id": runner_id },
                        }));
                    (
                        Status::CREATED,
                        Json(json!({ "id": id, "name": body["name"], "state": "running" })),
                    )
                }
            }),
        )
        .route(
            "/v1/admissions",
            post(move |Json(body): Json<Value>| {
                let log = Arc::clone(&admissions);
                async move {
                    let provider = body["provider"].as_str().unwrap_or_default().to_owned();
                    log.admissions
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push((
                            body["poolId"].as_str().unwrap_or_default().to_owned(),
                            provider.clone(),
                            body["reconcilePass"].as_i64().unwrap_or_default(),
                        ));
                    let meet = log
                        .admissions_meet
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .clone();
                    if let Some(meet) = meet {
                        let _ = tokio::time::timeout(Duration::from_secs(2), meet.wait()).await;
                    }
                    if provider == "tart" && log.tart_down.load(Ordering::SeqCst) {
                        return tart_agent_unavailable();
                    }
                    let refusal = log
                        .tart_admission_error
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .clone();
                    if provider == "tart"
                        && let Some(refusal) = refusal
                    {
                        return (Status::SERVICE_UNAVAILABLE, Json(refusal));
                    }
                    if provider == "tart" && log.tart_disk_full.load(Ordering::SeqCst) {
                        return (
                            Status::INSUFFICIENT_STORAGE,
                            Json(json!({
                                "code": "host_disk_guardrail",
                                "error": "the host has too little free disk space",
                            })),
                        );
                    }
                    let line = (provider == "tart")
                        .then(|| {
                            log.mac_line
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .as_mut()
                                .map(|line| {
                                    line.ask(
                                        body["poolId"].as_str().unwrap_or_default(),
                                        body["reconcilePass"].as_i64().unwrap_or_default(),
                                    )
                                })
                        })
                        .flatten();
                    if let Some(Some(lease)) = &line {
                        return (Status::OK, Json(json!({ "leaseId": lease })));
                    }
                    if line.is_some() || (provider == "tart" && log.every_slot_taken()) {
                        return (
                            Status::TOO_MANY_REQUESTS,
                            Json(json!({
                                "code": "vm_slot_busy",
                                "error": "Waiting for a macOS VM slot: position 1 of 1 in the queue. 2 of 2 slots in use (GridOps runners: 0; other software: 2 — runner-warm-1 (ci), runner-warm-2 (ci)).",
                            })),
                        );
                    }
                    if provider == "docker" && log.refuse_docker.load(Ordering::SeqCst) {
                        return (
                            Status::TOO_MANY_REQUESTS,
                            Json(json!({
                                "code": "host_capacity_exhausted",
                                "error": "the host has no safe capacity",
                            })),
                        );
                    }
                    (
                        Status::OK,
                        Json(json!({ "leaseId": uuid::Uuid::new_v4().to_string() })),
                    )
                }
            }),
        )
        .route(
            "/v1/vm-slots",
            get(move || {
                let log = Arc::clone(&slots);
                async move {
                    let line = log
                        .mac_line
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .as_ref()
                        .map(|line| {
                            let queue = line
                                .pools()
                                .iter()
                                .map(|pool| json!({ "poolId": pool }))
                                .collect::<Vec<_>>();
                            (line.free.min(2) as u64, queue)
                        });
                    let (in_use, free) = if let Some((free, queue)) = line {
                        return Json(json!({
                            "vmSlots": { "limit": 2, "inUse": 2 - free, "free": free, "queue": queue }
                        }));
                    } else if log.every_slot_taken() {
                        (2, 0)
                    } else {
                        (
                            log.slots_in_use.load(Ordering::SeqCst),
                            log.slots_free.load(Ordering::SeqCst),
                        )
                    };
                    Json(json!({ "vmSlots": { "limit": 2, "inUse": in_use, "free": free } }))
                }
            }),
        )
        .route(
            "/v1/runners/{id}",
            delete(move |Path(id): Path<String>| {
                let log = Arc::clone(&removals);
                async move {
                    log.removed
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push(id.clone());
                    if id.starts_with("tart-") && log.tart_down.load(Ordering::SeqCst) {
                        return tart_agent_unavailable().into_response();
                    }
                    if log.removal_fails.load(Ordering::SeqCst) {
                        return (
                            Status::INTERNAL_SERVER_ERROR,
                            Json(json!({
                                "code": "docker_error",
                                "error": "Docker could not remove the runner container",
                            })),
                        )
                            .into_response();
                    }
                    // The manager's own answer: the API reads its body.
                    Json(json!({ "status": "deleted" })).into_response()
                }
            }),
        )
        // Lease releases and anything else: done, and recorded.
        .fallback(
            move |method: axum::http::Method, uri: axum::http::Uri| {
                let log = Arc::clone(&others);
                async move {
                    if let Some(lease) = uri.path().strip_prefix("/v1/admissions/")
                        && let Some(line) = log
                            .mac_line
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .as_mut()
                    {
                        line.gave_back(lease);
                    }
                    log.other_requests
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push(format!("{method} {}", uri.path()));
                    Status::NO_CONTENT
                }
            },
        );
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
    let url = format!("http://{}/", listener.local_addr()?);
    tokio::spawn(async move { axum::serve(listener, app).await });
    Ok((url, log))
}

/// The runner registrations the fake GitHub was asked to remove: the paths.
pub(crate) type GitHubRemovals = Arc<Mutex<Vec<String>>>;

/// A just-in-time registration GitHub accepted: where the runner was
/// registered (`orgs/{org}` or `repos/{owner}/{repository}`), under which name
/// and with which labels.
#[derive(Clone, Debug)]
pub(crate) struct Registration {
    pub(crate) target: String,
    pub(crate) name: String,
    pub(crate) labels: Vec<String>,
}

/// How the fake GitHub answers just-in-time runner registrations.
#[derive(Default)]
pub(crate) struct GitHubRegistrations {
    /// While set, every registration is refused with `409 Conflict`, and the
    /// name it asked for is listed as held by an online runner, which GitHub
    /// never lets a new registration replace (#130).
    pub(crate) conflict: AtomicBool,
    /// Registrations asked for, refused or not.
    pub(crate) asked: AtomicU64,
    /// How long GitHub takes to answer a registration, in milliseconds.
    pub(crate) delay_millis: AtomicU64,
    /// The name the online runner holds: the last one refused.
    held: Mutex<Option<String>>,
    /// The registrations accepted, in order.
    accepted: Mutex<Vec<Registration>>,
    /// What GitHub answers for any other `GET`, by path and query: runs and
    /// their jobs, for the periodic sync. Anything else is not found.
    pub(crate) pages: Mutex<HashMap<String, Value>>,
    /// What GitHub answers when asked about one runner, by path: the HTTP
    /// status and the body. A runner that is not here is not found.
    pub(crate) runner_answers: Mutex<HashMap<String, (u16, Value)>>,
    /// The runners GitHub lists for an organization, for a lookup by name.
    pub(crate) listed_runners: Mutex<Vec<Value>>,
    /// The paths of the runners it was asked about, in order.
    pub(crate) runners_asked: Mutex<Vec<String>>,
    /// While set, an answer about one runner is given only once as many are
    /// being asked for as the barrier counts (or after two seconds), so that
    /// many passes decide about the same runner at once (#405).
    pub(crate) lookups_meet: Mutex<Option<Arc<tokio::sync::Barrier>>>,
    /// While set, an answer about one runner never comes (within an hour on
    /// `tokio`'s clock), as when GitHub hangs (#405).
    pub(crate) lookups_hang: Mutex<bool>,
    /// The paths of `GET`s to which alone an answer never comes (#434).
    pub(crate) hangs_about: Mutex<Vec<String>>,
    /// What GitHub answers when asked to remove a runner's registration, by path;
    /// else it removes it. With status 0 no answer ever comes (#434).
    pub(crate) removal_answers: Mutex<HashMap<String, (u16, Value)>>,
    /// While set, every request whose path starts with the text gets this status,
    /// with GitHub's headers of a used-up rate limit if the flag is set (#434).
    pub(crate) outage: Mutex<Option<(&'static str, u16, bool)>>,
}

impl GitHubRegistrations {
    pub(crate) fn accepted(&self) -> Vec<Registration> {
        self.accepted
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn accept(&self, target: String, body: &Value) {
        self.accepted
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(Registration {
                target,
                name: body["name"].as_str().unwrap_or_default().to_owned(),
                labels: serde_json::from_value(body["labels"].clone()).unwrap_or_default(),
            });
    }

    /// `GET` of one runner.
    async fn runner(&self, path: String) -> (axum::http::StatusCode, axum::Json<Value>) {
        self.runners_asked
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(path.clone());
        let meet = self
            .lookups_meet
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(meet) = meet {
            let _ = tokio::time::timeout(Duration::from_secs(2), meet.wait()).await;
        }
        let hang = *self
            .lookups_hang
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if hang {
            tokio::time::sleep(Duration::from_secs(3600)).await;
        }
        let (status, body) = self
            .runner_answers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&path)
            .cloned()
            .unwrap_or_else(|| (404, json!({ "message": "Not Found" })));
        (
            axum::http::StatusCode::from_u16(status)
                .unwrap_or(axum::http::StatusCode::INTERNAL_SERVER_ERROR),
            axum::Json(body),
        )
    }

    fn held(&self) -> Option<String> {
        self.held
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

/// A fake GitHub that hands out installation tokens and just-in-time runner
/// configurations, says how a runner is, and removes runner registrations.
async fn fake_github() -> Result<(String, GitHubRemovals, Arc<GitHubRegistrations>)> {
    use axum::{
        Json, Router,
        extract::Path,
        http::StatusCode as Status,
        routing::{delete, get, post},
    };
    let next_runner = Arc::new(AtomicU64::new(1));
    let next_repository_runner = Arc::clone(&next_runner);
    let removals = GitHubRemovals::default();
    let removed = Arc::clone(&removals);
    let registrations = Arc::new(GitHubRegistrations::default());
    let registering = Arc::clone(&registrations);
    let registering_to_repositories = Arc::clone(&registrations);
    let listing = Arc::clone(&registrations);
    let reading = Arc::clone(&registrations);
    let asking = Arc::clone(&registrations);
    let asking_repositories = Arc::clone(&registrations);
    let removed_from_repositories = Arc::clone(&removals);
    let failing = Arc::clone(&registrations);
    let app = Router::new()
        .route(
            "/app/installations/{id}/access_tokens",
            post(|| async {
                Json(json!({ "token": "[REDACTED]", "expires_at": "2099-01-01T00:00:00Z" }))
            }),
        )
        .route(
            "/orgs/{org}/actions/runners/generate-jitconfig",
            post(move |Path(org): Path<String>, Json(body): Json<Value>| {
                let id = next_runner.fetch_add(1, Ordering::SeqCst);
                let registrations = Arc::clone(&registering);
                async move {
                    registrations.asked.fetch_add(1, Ordering::SeqCst);
                    let delay = registrations.delay_millis.load(Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(delay)).await;
                    if registrations.conflict.load(Ordering::SeqCst) {
                        *registrations
                            .held
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner) =
                            body["name"].as_str().map(str::to_owned);
                        return (
                            Status::CONFLICT,
                            Json(json!({
                                "message": "Already exists - A runner with the name already exists.",
                            })),
                        );
                    }
                    registrations.accept(format!("orgs/{org}"), &body);
                    (
                        Status::OK,
                        Json(json!({
                            "runner": { "id": id, "name": body["name"], "status": "offline", "busy": false },
                            "encoded_jit_config": "jit",
                        })),
                    )
                }
            }),
        )
        .route(
            "/repos/{owner}/{repository}/actions/runners/generate-jitconfig",
            post(move |Path((owner, repository)): Path<(String, String)>, Json(body): Json<Value>| {
                let id = next_repository_runner.fetch_add(1, Ordering::SeqCst);
                let registrations = Arc::clone(&registering_to_repositories);
                async move {
                    registrations.accept(format!("repos/{owner}/{repository}"), &body);
                    Json(json!({
                        "runner": { "id": id, "name": body["name"], "status": "offline", "busy": false },
                        "encoded_jit_config": "jit",
                    }))
                }
            }),
        )
        .route(
            "/orgs/{org}/actions/runners/registration-token",
            post(|| async {
                Json(json!({ "token": "fake-registration", "expires_at": "2099-01-01T00:00:00Z" }))
            }),
        )
        // Only while registrations conflict: the online runner holding the
        // name. Otherwise not found, as before this route existed.
        .route(
            "/orgs/{org}/actions/runners",
            get(move || {
                let registrations = Arc::clone(&listing);
                async move {
                    match registrations.held() {
                        Some(name) if registrations.conflict.load(Ordering::SeqCst) => (
                            Status::OK,
                            Json(json!({
                                "total_count": 1,
                                "runners": [{ "id": 7001, "name": name, "status": "online", "busy": false }],
                            })),
                        ),
                        _ => {
                            let listed = registrations
                                .listed_runners
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .clone();
                            if listed.is_empty() {
                                (Status::NOT_FOUND, Json(json!({ "message": "Not Found" })))
                            } else {
                                (
                                    Status::OK,
                                    Json(json!({ "total_count": listed.len(), "runners": listed })),
                                )
                            }
                        }
                    }
                }
            }),
        )
        .route(
            "/orgs/{org}/actions/runners/{id}",
            delete(move |Path((org, id)): Path<(String, String)>| {
                let removed = Arc::clone(&removed);
                async move {
                    removed
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push(format!("/orgs/{org}/actions/runners/{id}"));
                    Status::NO_CONTENT
                }
            })
            .get(move |uri: axum::http::Uri| {
                let asking = Arc::clone(&asking);
                async move { asking.runner(uri.path().to_owned()).await }
            }),
        )
        .route(
            "/repos/{owner}/{repository}/actions/runners/{id}",
            delete(move |uri: axum::http::Uri| {
                let removed = Arc::clone(&removed_from_repositories);
                async move {
                    removed
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push(uri.path().to_owned());
                    Status::NO_CONTENT
                }
            })
            .get(move |uri: axum::http::Uri| {
                let asking = Arc::clone(&asking_repositories);
                async move { asking.runner(uri.path().to_owned()).await }
            }),
        )
        .fallback(move |uri: axum::http::Uri| {
            let reading = Arc::clone(&reading);
            async move {
                let asked = uri.path_and_query().map(ToString::to_string);
                let page = asked.and_then(|asked| {
                    reading
                        .pages
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .get(&asked)
                        .cloned()
                });
                match page {
                    Some(page) => (Status::OK, Json(page)),
                    None => (Status::NOT_FOUND, Json(json!({ "message": "Not Found" }))),
                }
            }
        })
        .layer(axum::middleware::from_fn(
            move |request: axum::extract::Request, next: axum::middleware::Next| {
                let removal = (request.method() == axum::http::Method::DELETE)
                    .then(|| {
                        failing
                            .removal_answers
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .get(request.uri().path())
                            .cloned()
                    })
                    .flatten();
                let outage = *failing
                    .outage
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let hangs = request.method() == axum::http::Method::GET
                    && failing
                        .hangs_about
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .iter()
                        .any(|path| path == request.uri().path());
                async move {
                    use axum::response::IntoResponse as _;
                    if hangs {
                        tokio::time::sleep(Duration::from_secs(3600)).await;
                    }
                    if let Some((status, body)) = removal {
                        if status == 0 {
                            tokio::time::sleep(Duration::from_secs(3600)).await;
                        }
                        let status =
                            Status::from_u16(status).unwrap_or(Status::INTERNAL_SERVER_ERROR);
                        return (status, Json(body)).into_response();
                    }
                    match outage {
                        Some((prefix, status, limited))
                            if request.uri().path().starts_with(prefix) =>
                        {
                            let status =
                                Status::from_u16(status).unwrap_or(Status::INTERNAL_SERVER_ERROR);
                            let left = if limited { "0" } else { "4000" };
                            let body = Json(json!({ "message": "GitHub is out" }));
                            (status, [("x-ratelimit-remaining", left)], body).into_response()
                        }
                        _ => next.run(request).await,
                    }
                }
            },
        ));
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
    let url = format!("http://{}", listener.local_addr()?);
    tokio::spawn(async move { axum::serve(listener, app).await });
    Ok((url, removals, registrations))
}

pub(crate) struct Setup {
    pub(crate) app: Reconciler,
    pub(crate) manager: Arc<ManagerLog>,
    /// The GitLab every connection talks to (`app.gitlab`).
    pub(crate) gitlab: FakeGitLab,
    /// Runner registrations removed from GitHub.
    pub(crate) github_removals: GitHubRemovals,
    /// How GitHub answers runner registrations.
    pub(crate) github_registrations: Arc<GitHubRegistrations>,
    // Last, so the folder is removed after everything that uses it is dropped.
    directory: tempfile::TempDir,
}

/// A private key for the stand-in GitHub App, the same for every test of the
/// program: making one takes a test build 0.2 s of processor time.
pub(crate) fn app_key() -> Result<String> {
    static KEY: Mutex<Option<String>> = Mutex::new(None);
    let mut key = KEY.lock().unwrap_or_else(PoisonError::into_inner);
    if key.is_none() {
        *key = Some(
            rsa::RsaPrivateKey::new(&mut rsa::rand_core::OsRng, 2048)?
                .to_pkcs1_pem(LineEnding::LF)?
                .to_string(),
        );
    }
    key.clone().context("the key was just made")
}

impl Setup {
    /// A Tart pool (`pool-mac`, visited first) and a Docker pool
    /// (`pool-linux`), each wanting one runner, plus the pools in `extra`
    /// (SQL), with the built-in host on.
    pub(crate) async fn new(extra: &str, watch_interval: Duration) -> Result<Self> {
        let directory_temp = tempfile::Builder::new()
            .prefix("gridops-starts-test-")
            .tempdir()?;
        let directory = directory_temp.path().to_path_buf();
        let database = connect_database_path(&directory.join("gridops.sqlite")).await?;
        let (manager_url, manager) = fake_manager().await?;
        let (github_url, github_removals, github_registrations) = fake_github().await?;
        let config = Config::from_env()?
            .with_github_api_url(reqwest::Url::parse(&github_url)?)
            .with_manager(reqwest::Url::parse(&manager_url)?, "manager-token")
            .with_log_directory(directory.join("logs"));
        let vault = Vault::new([0; 32], b"reconciler-test".to_vec());
        let key = app_key()?;
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            r#"
            INSERT OR REPLACE INTO settings (key,value,updated_at) VALUES ('{builtin}','true',1);
            INSERT INTO installations (id,account_id,account_login,account_type,target_type,repository_selection,created_at,updated_at)
              VALUES (1,1,'octo-org','Organization','Organization','all',1,1);
            INSERT INTO runner_pools (id,installation_id,name,scope,image,provider,providers,docker_image,tart_image,desired_count,autoscaling_enabled,created_at,updated_at)
              VALUES ('pool-mac',1,'mac','organization','base','tart','["tart"]','','base',1,0,1,1),
                     ('pool-linux',1,'linux','organization','runner:latest','docker','["docker"]','runner:latest','',1,0,2,2);
            {extra}
            "#,
            builtin = gridops_core::builtin_host::SETTING_KEY,
        )))
        .execute(&database)
        .await?;
        for (name, value) in [("github.app_id", "1"), ("github.app_private_key", &key)] {
            sqlx::query("INSERT INTO runtime_secrets (key,value,updated_at) VALUES (?,?,1)")
                .bind(name)
                .bind(vault.seal(value)?)
                .execute(&database)
                .await?;
        }
        let gitlab = FakeGitLab::default();
        let app = Reconciler {
            github: GitHubClient::new(config.clone())?,
            config,
            database,
            bitbucket: BitbucketClient::new()?,
            gitlab: Arc::new(gitlab.clone()),
            vault,
            http: reqwest::Client::new(),
            pass: Arc::default(),
            tart: Arc::new(tart_lane::TartLane::new(Arc::default(), watch_interval)),
            sightings: Arc::default(),
            early: Arc::default(),
            demands: Arc::default(),
            kept_places: Arc::default(),
        };
        Ok(Self {
            app,
            manager,
            gitlab,
            github_removals,
            github_registrations,
            directory: directory_temp,
        })
    }

    /// The pool's runners that are not deleted: status, and whether the
    /// manager has started them.
    pub(crate) async fn runners(&self, pool_id: &str) -> Result<Vec<(String, bool)>> {
        Ok(sqlx::query_as::<_, (String, bool)>(
            "SELECT status,container_id IS NOT NULL FROM runners WHERE pool_id=? AND deleted_at IS NULL ORDER BY created_at",
        )
        .bind(pool_id)
        .fetch_all(&self.app.database)
        .await?)
    }

    /// Waits, at most five seconds, for the Tart start the pass handed over
    /// to reach the manager: the pass does not wait for it.
    pub(crate) async fn tart_start_reached_manager(&self) -> Result<()> {
        tokio::time::timeout(Duration::from_secs(5), async {
            while self.manager.starts("tart").is_empty() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .context("the Tart start did not reach the manager")
    }

    /// Waits, at most five seconds, for the Tart start under way to end.
    pub(crate) async fn tart_start_ended(&self) -> Result<()> {
        tokio::time::timeout(Duration::from_secs(5), async {
            while self.app.tart.claimed() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .context("the Tart start did not end")
    }

    /// Another reconciler process against the same database file, manager and
    /// GitHub, with its own connections.
    pub(crate) async fn second_reconciler(&self) -> Result<Reconciler> {
        Ok(Reconciler {
            database: connect_database_path(&self.directory.path().join("gridops.sqlite")).await?,
            pass: Arc::default(),
            tart: Arc::new(tart_lane::TartLane::new(
                Arc::default(),
                tart_lane::SLOT_WATCH_INTERVAL,
            )),
            sightings: Arc::default(),
            early: Arc::default(),
            demands: Arc::default(),
            kept_places: Arc::default(),
            ..self.app.clone()
        })
    }

    pub(crate) async fn finish(self) -> Result<()> {
        self.app.database.close().await;
        Ok(())
    }
}

/// A pass may take this long here; it would take as long as the Tart start
/// if it waited for it, and that start never ends unless the test lets it.
pub(crate) const PASS_LIMIT: Duration = Duration::from_secs(10);

/// Part 1 of the task: a Tart start no longer holds up the pass. The pools
/// after it, Docker's among them, get their runners while it runs, and the
/// next pass neither starts the Tart pool again nor asks for a Tart runner
/// for another pool while it runs.
#[tokio::test]
async fn a_tart_start_runs_beside_the_pass_and_is_started_once() -> Result<()> {
    let setup = Setup::new(
        r#"INSERT INTO runner_pools (id,installation_id,name,scope,image,provider,providers,docker_image,tart_image,desired_count,autoscaling_enabled,created_at,updated_at)
             VALUES ('pool-mac-2',1,'mac-2','organization','base','tart','["tart"]','','base',1,0,3,3);"#,
        tart_lane::SLOT_WATCH_INTERVAL,
    )
    .await?;

    let first_pass = tokio::time::timeout(PASS_LIMIT, run_pass(&setup.app)).await;
    assert!(
        first_pass.is_ok(),
        "the pass waited for the Tart start, which has not ended"
    );
    setup.tart_start_reached_manager().await?;
    assert_eq!(setup.manager.starts("tart"), ["pool-mac"]);
    assert_eq!(
        setup.runners("pool-mac").await?,
        [("starting".to_owned(), false)],
        "the Tart runner is recorded, starting"
    );
    assert_eq!(
        setup.runners("pool-linux").await?,
        [("online".to_owned(), true)],
        "the Docker pool after it got its runner in the same pass"
    );
    assert_eq!(
        setup.manager.admissions("tart"),
        [(
            "pool-mac".to_owned(),
            setup.app.pass.load(Ordering::Relaxed)
        )],
        "no second Tart runner is asked for while one starts"
    );
    let round = setup.app.pass.load(Ordering::Relaxed);

    // The next pass, the start still under way: nothing is started again.
    tokio::time::timeout(PASS_LIMIT, run_pass(&setup.app)).await?;
    assert_eq!(setup.manager.starts("tart"), ["pool-mac"], "started once");
    assert_eq!(setup.manager.admissions("tart").len(), 1);
    assert_eq!(setup.runners("pool-mac").await?.len(), 1);
    assert_eq!(setup.runners("pool-mac-2").await?, []);
    assert_eq!(setup.manager.starts("docker"), ["pool-linux"]);

    // The start ends; the pass is woken, records it, and asks for the pool
    // held back, in the round that was open when it was held back.
    let woken = setup.app.tart.wake().notified();
    setup.manager.tart_gate.add_permits(1);
    setup.tart_start_ended().await?;
    tokio::time::timeout(Duration::from_secs(1), woken)
        .await
        .context("the end of the Tart start wakes the pass")?;
    tokio::time::timeout(PASS_LIMIT, run_pass(&setup.app)).await?;
    assert_eq!(
        setup.runners("pool-mac").await?,
        [("online".to_owned(), true)]
    );
    assert_eq!(
        setup.manager.admissions("tart"),
        [
            ("pool-mac".to_owned(), round),
            ("pool-mac-2".to_owned(), round)
        ],
        "a pool held back keeps the round, so it keeps its place in the line"
    );
    let reconciled: String = sqlx::query_scalar(
        "SELECT metadata FROM runner_events WHERE pool_id='pool-mac' AND event='Pool reconciled'",
    )
    .fetch_one(&setup.app.database)
    .await?;
    assert_eq!(
        serde_json::from_str::<Value>(&reconciled)?["provisioned"],
        1,
        "the pass that records the start counts it"
    );
    setup.manager.tart_gate.add_permits(1);
    setup.tart_start_ended().await?;
    setup.finish().await
}

/// A probe that works after the circuit opened shows the pool as it is now,
/// not `blocked` until the next pass (follow-up from #108).
#[tokio::test]
async fn a_successful_probe_clears_the_blocked_state_in_the_same_pass() -> Result<()> {
    let setup = Setup::new(
        r#"UPDATE runner_pools SET desired_count=0 WHERE id IN ('pool-mac','pool-linux');
           INSERT INTO runner_pools (id,installation_id,name,scope,image,provider,providers,docker_image,tart_image,desired_count,autoscaling_enabled,state,provision_failure_count,provision_circuit_open,provision_retry_at,created_at,updated_at)
             VALUES ('pool-probe',1,'probe','organization','runner:latest','docker','["docker"]','runner:latest','',1,0,'blocked',3,1,1,3,3);"#,
        tart_lane::SLOT_WATCH_INTERVAL,
    )
    .await?;

    tokio::time::timeout(PASS_LIMIT, run_pass(&setup.app)).await?;

    assert_eq!(setup.manager.starts("docker"), ["pool-probe"], "the probe");
    let (state, failures, circuit_open, retry_at): (String, i64, bool, Option<i64>) =
        sqlx::query_as(
            "SELECT state,provision_failure_count,provision_circuit_open,provision_retry_at FROM runner_pools WHERE id='pool-probe'",
        )
        .fetch_one(&setup.app.database)
        .await?;
    assert_eq!(
        (failures, circuit_open, retry_at),
        (0, false, None),
        "the probe cleared the circuit"
    );
    assert_eq!(state, "active", "and the pool says so in the same pass");
    setup.finish().await
}

/// A Tart start that fails in the background counts towards its pool's
/// provisioning circuit, and is reported, exactly as a failed start in the
/// pass was: here the third failure in a row opens the circuit.
#[tokio::test]
async fn a_failed_background_tart_start_opens_the_circuit_as_before() -> Result<()> {
    let setup = Setup::new(
        "UPDATE runner_pools SET provision_failure_count=2 WHERE id='pool-mac';",
        tart_lane::SLOT_WATCH_INTERVAL,
    )
    .await?;
    setup.manager.tart_fails.store(true, Ordering::SeqCst);
    tokio::time::timeout(PASS_LIMIT, run_pass(&setup.app)).await?;
    setup.manager.tart_gate.add_permits(1);
    setup.tart_start_ended().await?;
    tokio::time::timeout(PASS_LIMIT, run_pass(&setup.app)).await?;

    let (state, failures, circuit_open, retry_at): (String, i64, bool, Option<i64>) =
        sqlx::query_as(
            "SELECT state,provision_failure_count,provision_circuit_open,provision_retry_at FROM runner_pools WHERE id='pool-mac'",
        )
        .fetch_one(&setup.app.database)
        .await?;
    assert_eq!((failures, circuit_open), (3, true));
    assert_eq!(state, "blocked");
    assert!(retry_at.is_some_and(|at| at > now_millis() + 14 * 60_000));
    let events = sqlx::query_scalar::<_, String>(
        "SELECT event FROM runner_events WHERE pool_id='pool-mac' ORDER BY created_at,rowid",
    )
    .fetch_all(&setup.app.database)
    .await?;
    for event in [
        "Runner provisioning failed",
        "Provisioning circuit opened",
        "Pool reconciliation failed",
    ] {
        assert!(
            events.iter().any(|seen| seen == event),
            "{event}: {events:?}"
        );
    }
    let failed: Vec<(String, Option<String>)> =
        sqlx::query_as("SELECT status,failure_reason FROM runners WHERE pool_id='pool-mac'")
            .fetch_all(&setup.app.database)
            .await?;
    assert_eq!(failed.len(), 1);
    // Marked failed when the start failed; the pass that recorded it has
    // already cleared it away, as it clears every failed runner.
    assert!(
        ["failed", "deleted"].contains(&failed[0].0.as_str()),
        "{failed:?}"
    );
    assert!(
        failed[0]
            .1
            .as_deref()
            .is_some_and(|reason| reason.contains("[tart_agent_error]")),
        "{failed:?}"
    );
    // The open circuit holds the next start back.
    tokio::time::timeout(PASS_LIMIT, run_pass(&setup.app)).await?;
    assert_eq!(setup.manager.starts("tart").len(), 1);
    setup.finish().await
}

/// Part 2 of the task: a macOS VM slot that frees while a pool waits in the
/// line for one goes to that pool at once, not on the next scheduled pass
/// (here an hour away).
#[tokio::test]
async fn a_freed_slot_starts_the_head_of_the_line_without_waiting_for_the_next_pass() -> Result<()>
{
    let setup = Setup::new(
        "INSERT OR REPLACE INTO settings (key,value,updated_at) VALUES ('reconcileIntervalSeconds','3600',1);",
        Duration::from_millis(50),
    )
    .await?;
    setup.manager.refuse_tart.store(true, Ordering::SeqCst);
    setup.manager.slots_in_use.store(2, Ordering::SeqCst);
    let passes = tokio::spawn(run_passes(setup.app.clone()));
    let watcher = tokio::spawn(watch_vm_slots(setup.app.clone()));

    let refused = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let waiting: Option<String> =
                sqlx::query_scalar("SELECT state FROM runner_pools WHERE id='pool-mac'")
                    .fetch_optional(&setup.app.database)
                    .await?;
            if waiting.as_deref() == Some("waiting") {
                return Result::<()>::Ok(());
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert!(
        matches!(refused, Ok(Ok(()))),
        "the first pass finds no slot"
    );
    assert_eq!(setup.manager.admissions("tart").len(), 1);
    // Several looks at the full slots wake nothing.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(setup.manager.admissions("tart").len(), 1, "nothing freed");

    // A VM of other software stops.
    setup.manager.refuse_tart.store(false, Ordering::SeqCst);
    setup.manager.slots_free.store(1, Ordering::SeqCst);
    setup.manager.slots_in_use.store(1, Ordering::SeqCst);
    setup.manager.tart_gate.add_permits(1);
    let started = tokio::time::timeout(Duration::from_secs(5), async {
        while setup.runners("pool-mac").await? != [("online".to_owned(), true)] {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Result::<()>::Ok(())
    })
    .await;
    assert!(
        matches!(started, Ok(Ok(()))),
        "the head of the line started at once, not after the hour's interval"
    );
    assert_eq!(setup.manager.admissions("tart").len(), 2);
    passes.abort();
    watcher.abort();
    setup.finish().await
}

/// A runner whose Tart start runs beside the pass has no VM yet, so a pass
/// that no longer wants it (here its pool was paused) leaves it until the
/// start has ended, and removes it then. Removed earlier, the VM the start
/// was about to boot would run on with no runner to account for it.
#[tokio::test]
async fn a_runner_whose_tart_start_is_under_way_is_removed_only_once_it_has_ended() -> Result<()> {
    let setup = Setup::new("", tart_lane::SLOT_WATCH_INTERVAL).await?;
    tokio::time::timeout(PASS_LIMIT, run_pass(&setup.app)).await?;
    sqlx::query("UPDATE runner_pools SET paused=1 WHERE id='pool-mac'")
        .execute(&setup.app.database)
        .await?;
    tokio::time::timeout(PASS_LIMIT, run_pass(&setup.app)).await?;
    assert_eq!(
        setup.runners("pool-mac").await?,
        [("starting".to_owned(), false)],
        "left alone while its start runs"
    );
    setup.manager.tart_gate.add_permits(1);
    setup.tart_start_ended().await?;
    tokio::time::timeout(PASS_LIMIT, run_pass(&setup.app)).await?;
    assert_eq!(setup.runners("pool-mac").await?, [], "removed once started");
    setup.finish().await
}

/// #402: a pass can have loaded a pool before its delete request. It records
/// and starts no runner for it, on the built-in host or on fleet machines,
/// and gives back the capacity and the Tart lane it had taken.
#[tokio::test]
async fn a_pass_that_loaded_a_pool_before_its_deletion_starts_no_runner_for_it() -> Result<()> {
    const PROFILE: &str = "40000000-0000-4000-8000-000000000402";
    // Beside the two pools on the built-in host, one that runs on machines.
    let setup = Setup::new(
        &format!(
            r#"INSERT INTO runner_pools (id,installation_id,name,scope,image,provider,providers,docker_image,tart_image,desired_count,min_count,autoscaling_enabled,created_at,updated_at)
                 VALUES ('pool-fleet',1,'fleet','organization','runner:latest','docker','["docker"]','runner:latest','',1,1,0,3,3);
               INSERT INTO pool_execution_profiles (id,pool_id,name,enabled,runtime_kind,execution_os,architecture,mode,image,cpu_millis,memory_mib,disk_bytes,placement,created_at,updated_at)
                 VALUES ('{PROFILE}','pool-fleet','linux',1,'docker','linux','x64','ephemeral','runner:latest',1000,1024,0,'machines',1,1);"#
        ),
        tart_lane::SLOT_WATCH_INTERVAL,
    )
    .await?;
    let database = &setup.app.database;
    let target = gridops_core::fleet::targets::pool_targets(database, "pool-fleet")
        .await?
        .into_iter()
        .next()
        .context("pool-fleet has an organization fleet target")?;
    sqlx::query("INSERT INTO profile_ci_targets (profile_id,target_id,enabled) VALUES (?,?,1)")
        .bind(PROFILE)
        .bind(&target)
        .execute(database)
        .await?;
    let loaded = load_pools(database).await?;
    assert_eq!(loaded.len(), 3);
    sqlx::query("UPDATE runner_pools SET paused=1,state='deleting'")
        .execute(database)
        .await?;
    let view = ManagerView {
        container_states: HashMap::new(),
        exit_reasons: HashMap::new(),
        unavailable_providers: HashSet::new(),
        provider_errors: HashMap::new(),
    };
    for pool in &loaded {
        reconcile_pool(&setup.app, pool, &view, false, true, PassKind::Normal).await?;
    }

    let recorded: (i64, i64) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM runners),(SELECT COUNT(*) FROM workload_intents)",
    )
    .fetch_one(database)
    .await?;
    assert_eq!(recorded, (0, 0), "(runners, fleet intents) recorded");
    assert_eq!(setup.manager.starts("tart"), Vec::<String>::new());
    assert_eq!(setup.manager.starts("docker"), Vec::<String>::new());
    // Both host pools got as far as their admission, and gave it back.
    assert_eq!(setup.manager.admissions("tart").len(), 1);
    assert_eq!(setup.manager.admissions("docker").len(), 1);
    let released = setup
        .manager
        .other_requests()
        .iter()
        .filter(|request| request.starts_with("DELETE /v1/admissions/"))
        .count();
    assert_eq!(released, 2, "capacity leases given back");
    assert!(!setup.app.tart.claimed(), "the Tart lane stayed taken");
    setup.finish().await
}
