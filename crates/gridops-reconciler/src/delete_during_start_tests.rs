//! A pool, or a single runner, is deleted while one of its runners starts
//! (#412): after the start has recorded the runner's row, before it has saved
//! the container's id. What is left of the runner afterwards, and for how long.
//!
//! Whole passes start the runner, on the built-in host through the stand-in
//! manager and GitHub of `start_tests`, or on the fleet machine of
//! `gitlab_lifecycle_tests::Fleet`, whose agent the tests play. The deletion
//! runs inside the call the start is waiting for: a proxy in front of the
//! stand-ins holds that one call, has the runner or pool deleted, and only
//! then passes it on ([`World::reached`]).
//!
//! The proxy also makes the stand-ins remember what a removal did, which the
//! other tests don't need: a removed container is no longer listed, GitHub
//! lists the registrations it holds, a persistent runner registers itself once
//! its container runs, and a runner whose registration was removed exits, since
//! it can't connect. No runner is ever given a job, and GitHub never forgets a
//! registration by itself: how long something is left is how long `GridOps`
//! leaves it.
//!
//! The API deletes pools and runners and has no library to call, so the
//! deletion is made of the same steps from what this crate can reach
//! ([`delete`]). With `GRIDOPS_TEST_API_BIN` set to a built `gridops-api`,
//! the tests start it on their own database and send it the operator's delete
//! request instead: without it, only the reconciler's version of a runner's
//! deletion is tested. One test can't do without the API and is ignored for
//! that reason. CI runs these tests both ways, that one included the second
//! time (part 4 of the Rust tests). The API's own tests delete runners during
//! its own starts too (`fleet_http/delete_during_start.rs`).

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Mutex, MutexGuard, PoisonError, atomic::AtomicBool},
};

use axum::{
    body::Bytes,
    http::{HeaderMap, Method as Verb, StatusCode as Status, Uri, header},
    response::{IntoResponse as _, Response},
};
use gitlab_lifecycle_tests::Fleet;
use gridops_core::fleet::{
    protocol::outcomes::{CommandOutcome, FailureCode, SuccessEvidence},
    targets::{self, PoolDeletion},
};

use super::*;
use start_tests::{GitHubRegistrations, GitHubRemovals, ManagerLog, PASS_LIMIT, Setup};

// Shared with the API's own tests: starts the binary and proves it is ours.
#[path = "../../gridops-api/tests/support/api_process.rs"]
mod api_process;

const MINUTE: i64 = 60_000;
const DAY: i64 = 24 * 60;

/// The simulated minutes after the start at which the tests look again, each
/// after two passes. The clean-ups that could apply are done every pass or put
/// off for an hour at most; the longest retention of anything to do with a
/// runner is 90 days.
const LOOKS: [i64; 8] = [0, 1, 10, 60, 180, DAY, 32 * DAY, 91 * DAY];

/// The call of the start during which the deletion runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum During {
    /// The machine's agent is asked to prepare the runner's environment.
    Preparation,
    /// GitHub is asked for the runner's registration, or for the token with
    /// which a persistent runner registers itself, and has not answered yet.
    Registration,
    /// The manager, or the machine's agent, is asked to start the runner's
    /// container (or VM), and has not made it yet.
    ContainerStart,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum What {
    /// The control: the same set-up without a deletion.
    Nothing,
    Pool,
    Runner,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Deletion {
    NotAsked,
    Done,
    /// Refused with nothing changed: a workload may be on a machine.
    Refused,
}

/// The runner that was starting, and how its deletion ended.
#[derive(Clone, Debug)]
struct Start {
    runner: String,
    name: String,
    deletion: Deletion,
}

/// What is left of one runner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Left {
    containers: usize,
    registrations: usize,
}

const NOTHING: Left = Left {
    containers: 0,
    registrations: 0,
};
const ONE_OF_EACH: Left = Left {
    containers: 1,
    registrations: 1,
};

/// Why the stand-in manager can't remove a container while its `removal_fails`.
const REMOVAL_REFUSED: &str = "Docker could not remove the runner container";

fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The stand-ins as the proxy and the tests see them, and the deletion to run.
struct World {
    what: What,
    during: During,
    pool: &'static str,
    manager: Arc<ManagerLog>,
    registrations: Arc<GitHubRegistrations>,
    removals: GitHubRemovals,
    /// The persistent runners that registered themselves, by name.
    self_registered: Mutex<Vec<String>>,
    /// The persistent runners whose container a machine has started and that
    /// have still to register: id and name.
    connecting: Mutex<Vec<(String, String)>>,
    /// The next runner whose container the manager is asked to remove registers
    /// itself just before that.
    registers_at_the_last_moment: AtomicBool,
    /// While set, a persistent runner in the built-in host's container has not
    /// registered itself yet, and one a machine starts never does.
    registers_late: AtomicBool,
    /// The next time GitHub is asked for its runners, a persistent one registers
    /// itself and its deletion renews the note just after GitHub has looked.
    renews_the_note: AtomicBool,
    /// While set, GitHub answers every removal of a registration with `502`.
    github_removals_fail: AtomicBool,
    /// GitHub registers a runner, and its answer does not arrive.
    loses_the_answer: AtomicBool,
    api: Option<Api>,
    /// Taken by the first start that reaches [`World::during`].
    armed: Mutex<Option<Reconciler>>,
    /// That start, or why its deletion could not be made.
    start: Mutex<Option<Result<Start, String>>>,
    /// The start does not wait for the deletion: it goes on once the deletion
    /// has read the runner's row and asks GitHub for its registration, and
    /// GitHub answers that only once the start has saved the container. Once the
    /// deletion has ended, GitHub answers at once again: a deleted pool leaves no
    /// row to wait for.
    overlaps: AtomicBool,
    /// The start has saved its container while the deletion still waited for
    /// GitHub.
    overtaken: AtomicBool,
    /// GitHub was asked for its runners.
    asked: tokio::sync::Notify,
    database: SqlitePool,
}

impl World {
    /// The start has made its call `during`: the deletion runs now, once.
    async fn reached(self: &Arc<Self>, during: During) {
        if during != self.during {
            return;
        }
        let Some(app) = lock(&self.armed).take() else {
            return;
        };
        let world = Arc::clone(self);
        let deletion = async move {
            let start = world.delete_the_starting_runner(&app).await;
            *lock(&world.start) = Some(start.map_err(|error| format!("{error:#}")));
        };
        if self.overlaps.load(Ordering::SeqCst) {
            tokio::spawn(deletion);
            let _ = tokio::time::timeout(PASS_LIMIT / 2, self.asked.notified()).await;
        } else {
            deletion.await;
        }
    }

    /// GitHub is asked for its runners: see [`World::overlaps`].
    async fn github_lists_its_runners(&self) {
        if !self.overlaps.load(Ordering::SeqCst) || lock(&self.start).is_some() {
            return;
        }
        self.asked.notify_one();
        let saved = async {
            while !sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM runners WHERE container_id IS NOT NULL)",
            )
            .fetch_one(&self.database)
            .await
            .unwrap_or(false)
            {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        if tokio::time::timeout(PASS_LIMIT / 2, saved).await.is_ok() {
            self.overtaken.store(true, Ordering::SeqCst);
        }
    }

    /// See [`World::renews_the_note`].
    async fn note_is_renewed(&self) -> Result<()> {
        if !self.renews_the_note.swap(false, Ordering::SeqCst) {
            return Ok(());
        }
        let (name,): (String,) = sqlx::query_as(
            "UPDATE github_runner_cleanup SET updated_at=updated_at+1 RETURNING runner_name",
        )
        .fetch_one(&self.database)
        .await?;
        lock(&self.self_registered).push(name);
        Ok(())
    }

    /// The manager is asked to remove `container`: see
    /// [`World::registers_at_the_last_moment`].
    fn container_goes(&self, container: &str) {
        if !self
            .registers_at_the_last_moment
            .swap(false, Ordering::SeqCst)
        {
            return;
        }
        for body in self.manager.bodies() {
            if let (Some(runner), Some(name)) = (body["runnerId"].as_str(), body["name"].as_str())
                && container == format!("ctr-{runner}")
            {
                lock(&self.self_registered).push(name.to_owned());
            }
        }
    }

    /// Waits for a deletion the start did not wait for.
    async fn deletion_ended(&self) {
        let ended = async {
            while lock(&self.start).is_none() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        let _ = tokio::time::timeout(PASS_LIMIT, ended).await;
    }

    async fn delete_the_starting_runner(&self, app: &Reconciler) -> Result<Start> {
        let starting: Vec<(String, String, String, bool)> = sqlx::query_as(
            "SELECT id,name,status,container_id IS NOT NULL OR container_name IS NOT NULL FROM runners WHERE pool_id=? AND deleted_at IS NULL",
        )
        .bind(self.pool)
        .fetch_all(&app.database)
        .await?;
        let [(runner, name, status, has_container)] = starting.as_slice() else {
            bail!("expected the one runner that is starting: {starting:?}");
        };
        if status != "starting" || *has_container {
            bail!("the deletion came too late: {starting:?}");
        }
        let deletion = match (self.what, &self.api) {
            (What::Nothing, _) => Deletion::NotAsked,
            (what, Some(api)) => api.delete(what, self.pool, runner).await?,
            (what, None) => delete(app, what, self.pool, runner).await?,
        };
        Ok(Start {
            runner: runner.clone(),
            name: name.clone(),
            deletion,
        })
    }

    /// The start that reached [`World::during`], once one has.
    fn started(&self) -> Result<Option<Start>> {
        lock(&self.start)
            .clone()
            .transpose()
            .map_err(|error| anyhow::anyhow!("the deletion failed: {error}"))
    }

    /// Every registration GitHub ever made: id and name.
    fn ever_registered(&self) -> Vec<(usize, String)> {
        let accepted = self.registrations.accepted().into_iter();
        // The stand-in numbers its own from 1, in order.
        (1..)
            .zip(accepted.map(|registration| registration.name))
            .chain((1_001..).zip(lock(&self.self_registered).clone()))
            .collect()
    }

    /// The registrations GitHub holds: id and name.
    fn registered(&self) -> Vec<(usize, String)> {
        let removed = lock(&self.removals).clone();
        self.ever_registered()
            .into_iter()
            .filter(|(id, _)| {
                !removed
                    .iter()
                    .any(|path| path.ends_with(&format!("/runners/{id}")))
            })
            .collect()
    }

    /// Whether the runner `name` was registered and its registration removed:
    /// it can't connect any more, so its process ends.
    fn deregistered(&self, name: &str) -> bool {
        self.ever_registered()
            .iter()
            .any(|(_, registered)| registered == name)
            && !self.registered().iter().any(|(_, held)| held == name)
    }
}

/// Deletes the pool or the runner with the steps of the API's
/// `resources::pool_deletion::delete_pool` and `runner_action` ("delete"). The
/// pool's own steps are the very functions the API calls. For a runner's it is
/// this crate's [`delete_runner`], the reconciler's version of the API's
/// `delete_runner_resources`: both remove the registration by the id on the row
/// or else by name, then the container if the row has one, then mark the row
/// deleted. They differ where the reconciler waits and the API, told to delete the
/// runner, does not: this one keeps a runner that has not failed when GitHub says
/// that it runs a job, or nothing (#452), so it is given one that has; and it
/// refuses one whose Tart start is under way in the same process. So the deletion is another process's, as during a
/// deploy, which knows of no such start. A fix in one of the two does not fix the
/// other.
async fn delete(app: &Reconciler, what: What, pool_id: &str, runner_id: &str) -> Result<Deletion> {
    let app = &Reconciler {
        tart: Arc::new(tart_lane::TartLane::new(
            Arc::default(),
            tart_lane::SLOT_WATCH_INTERVAL,
        )),
        ..app.clone()
    };
    let pool = load_pool(&app.database, pool_id)
        .await?
        .context("the pool")?;
    if what == What::Pool {
        match targets::mark_pool_deleting(&app.database, pool_id).await? {
            PoolDeletion::Marked => {}
            PoolDeletion::StillRunning => return Ok(Deletion::Refused),
            PoolDeletion::Gone => bail!("the pool is gone already"),
        }
    }
    let listed =
        manager_request::<ManagerRunners>(app, Method::GET, MANAGER_RUNNER_LIST, None).await?;
    let view = ManagerView::from_list(listed);
    for runner in runners(app, pool_id).await? {
        if what == What::Runner && runner.id != runner_id {
            continue;
        }
        let ordered = Runner {
            status: "failed".into(),
            ..runner
        };
        if !delete_runner(app, &view, &pool, &ordered).await? {
            bail!("the runner was not deleted: {ordered:?}");
        }
    }
    if what == What::Pool && !targets::delete_pool(&app.database, pool_id).await? {
        bail!("the pool was marked but not deleted");
    }
    Ok(Deletion::Done)
}

// ---------------------------------------------------------------------------
// The API itself, when a built one is given
// ---------------------------------------------------------------------------

struct Api {
    process: Child,
    origin: String,
    cookie: String,
    http: reqwest::Client,
}

impl Drop for Api {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

impl Api {
    /// The API at `GRIDOPS_TEST_API_BIN`, if set, on the database, manager and
    /// GitHub of `app`, with an administrator of its installation signed in.
    async fn from_env(app: &Reconciler) -> Result<Option<Self>> {
        let Some(binary) = std::env::var_os("GRIDOPS_TEST_API_BIN").map(PathBuf::from) else {
            return Ok(None);
        };
        let database: String =
            sqlx::query_scalar("SELECT file FROM pragma_database_list WHERE name='main'")
                .fetch_one(&app.database)
                .await?;
        let session = uuid::Uuid::new_v4().simple().to_string();
        let now = now_millis();
        sqlx::query("INSERT INTO users (id,github_id,login,role,access_token,last_login_at,created_at,updated_at) VALUES ('operator',1,'operator','admin','',?1,?1,?1)")
            .bind(now)
            .execute(&app.database)
            .await?;
        sqlx::query("INSERT INTO sessions (id,token_hash,user_id,expires_at,last_seen_at,created_at) VALUES ('operator',?1,'operator',?2+3600000,?2,?2)")
            .bind(gridops_core::crypto::hash_token(&session))
            .bind(now)
            .execute(&app.database)
            .await?;
        sqlx::query("INSERT INTO user_installations (user_id,installation_id,permission,created_at) VALUES ('operator',1,'admin',1)")
            .execute(&app.database)
            .await?;
        let cookie = format!("gridops_session={session}.{}", app.vault.sign(&session)?);
        let http = reqwest::Client::new();
        let (process, origin) =
            api_process::start(&http, std::iter::repeat(None), &cookie, |origin| {
                Self::spawn(&binary, app, &database, origin)
            })
            .await?;
        Ok(Some(Self {
            process,
            origin,
            cookie,
            http,
        }))
    }

    fn spawn(binary: &Path, app: &Reconciler, database: &str, origin: &str) -> Result<Child> {
        Ok(Command::new(binary)
            .env("GRIDOPS_BASE_URL", origin)
            .env("GRIDOPS_API_BIND", origin.trim_start_matches("http://"))
            .env("GRIDOPS_FLEET_ALLOW_LOOPBACK_HTTP", "true")
            .env("GRIDOPS_DATABASE_PATH", database)
            .env("GRIDOPS_LOG_DIRECTORY", app.config.log_directory())
            .env("GRIDOPS_MANAGER_URL", app.config.manager_url().as_str())
            .env("GRIDOPS_MANAGER_TOKEN", "manager-token")
            .env(
                "GRIDOPS_GITHUB_API_URL",
                app.config.github_api_url().as_str(),
            )
            .env("HTTPS_PROXY", "http://127.0.0.1:9")
            // The keys of `Setup`'s vault.
            .env("GRIDOPS_SESSION_SECRET", "reconciler-test")
            .env(
                "GRIDOPS_ENCRYPTION_KEY",
                "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
            )
            .env("GITHUB_CLIENT_ID", "delete-during-start")
            .env("GITHUB_CLIENT_SECRET", "delete-during-start")
            .env("GRIDOPS_GITHUB_WEBHOOK_ACTIVE", "false")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?)
    }

    /// The operator's "reconcile" of the pool, with which the API starts its
    /// missing Docker runners itself. Its answer is not looked at: with the pool
    /// gone meanwhile it is an error.
    async fn reconcile(&self, pool: &str) -> Result<()> {
        self.http
            .post(format!("{}/api/v1/runner-pools/{pool}/action", self.origin))
            .json(&json!({ "action": "reconcile" }))
            .header(header::COOKIE, &self.cookie)
            .header(header::ORIGIN, &self.origin)
            .send()
            .await?;
        Ok(())
    }

    async fn delete(&self, what: What, pool: &str, runner: &str) -> Result<Deletion> {
        let request = if what == What::Pool {
            self.http
                .delete(format!("{}/api/v1/runner-pools/{pool}", self.origin))
        } else {
            self.http
                .post(format!("{}/api/v1/runners/{runner}/action", self.origin))
                .json(&json!({ "action": "delete" }))
        };
        let answer = request
            .header(header::COOKIE, &self.cookie)
            .header(header::ORIGIN, &self.origin)
            .send()
            .await?;
        match answer.status() {
            StatusCode::OK => Ok(Deletion::Done),
            StatusCode::CONFLICT => Ok(Deletion::Refused),
            status => bail!(
                "the API answered the delete with {status}: {}",
                answer.text().await?
            ),
        }
    }
}

// ---------------------------------------------------------------------------
// The proxy
// ---------------------------------------------------------------------------

/// What the proxies need: set once the world is built, which needs their
/// addresses first.
type SharedWorld = Arc<std::sync::OnceLock<Arc<World>>>;

/// Serves the stand-in at `upstream`; answers the address to use instead.
async fn proxy(upstream: &reqwest::Url, world: SharedWorld) -> Result<reqwest::Url> {
    let upstream = upstream.as_str().trim_end_matches('/').to_owned();
    let http = reqwest::Client::new();
    let app = axum::Router::new().fallback(
        move |method: Verb, uri: Uri, headers: HeaderMap, body: Bytes| {
            let (upstream, http, world) = (upstream.clone(), http.clone(), Arc::clone(&world));
            async move {
                pass_on(&upstream, &http, world.get(), method, &uri, &headers, body)
                    .await
                    .unwrap_or_else(|error| {
                        (Status::BAD_GATEWAY, format!("{error:#}")).into_response()
                    })
            }
        },
    );
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
    let url = reqwest::Url::parse(&format!("http://{}/", listener.local_addr()?))?;
    tokio::spawn(async move { axum::serve(listener, app).await });
    Ok(url)
}

async fn pass_on(
    upstream: &str,
    http: &reqwest::Client,
    world: Option<&Arc<World>>,
    method: Verb,
    uri: &Uri,
    headers: &HeaderMap,
    body: Bytes,
) -> Result<Response> {
    let path = uri.path();
    if let Some(world) = world {
        if method == Verb::POST
            && (path.ends_with("/generate-jitconfig") || path.ends_with("/registration-token"))
        {
            world.reached(During::Registration).await;
        }
        if method == Verb::POST && path == "/v1/runners" {
            world.reached(During::ContainerStart).await;
        }
        if method == Verb::DELETE
            && let Some(container) = path.strip_prefix("/v1/runners/")
        {
            world.container_goes(container);
        }
        if method == Verb::DELETE
            && path.contains("/actions/runners/")
            && world.github_removals_fail.load(Ordering::SeqCst)
        {
            bail!("GitHub is out of order");
        }
        if method == Verb::GET && path.ends_with("/actions/runners") {
            world.github_lists_its_runners().await;
            let runners = world
                .registered()
                .into_iter()
                .map(|(id, name)| json!({ "id": id, "name": name, "status": "offline", "busy": false }))
                .collect::<Vec<_>>();
            world.note_is_renewed().await?;
            return Ok(
                axum::Json(json!({ "total_count": runners.len(), "runners": runners }))
                    .into_response(),
            );
        }
    }
    let asked = uri
        .path_and_query()
        .map_or(path, |asked| asked.as_str())
        .to_owned();
    let mut request = http
        .request(method.clone(), format!("{upstream}{asked}"))
        .body(body);
    for name in [header::AUTHORIZATION, header::CONTENT_TYPE] {
        if let Some(value) = headers.get(&name) {
            request = request.header(name, value);
        }
    }
    let answer = request.send().await?;
    let status = answer.status();
    if path.ends_with("/generate-jitconfig")
        && world.is_some_and(|world| world.loses_the_answer.load(Ordering::SeqCst))
    {
        bail!("GitHub's answer was lost");
    }
    let content_type = answer.headers().get(header::CONTENT_TYPE).cloned();
    let body = answer.bytes().await?;
    if let (Some(world), Verb::DELETE, true, Some(container)) = (
        world,
        method,
        status.is_success(),
        path.strip_prefix("/v1/runners/"),
    ) {
        lock(&world.manager.running).retain(|listed| listed["id"] != container);
    }
    let mut response = (status, body).into_response();
    if let Some(content_type) = content_type {
        response
            .headers_mut()
            .insert(header::CONTENT_TYPE, content_type);
    }
    Ok(response)
}

// ---------------------------------------------------------------------------
// The two hosts
// ---------------------------------------------------------------------------

enum Host {
    BuiltIn(Box<Setup>),
    Machine {
        fleet: Box<Fleet>,
        /// The runners the machine has a container of, running or not.
        containers: Mutex<BTreeSet<String>>,
    },
}

struct Scene {
    host: Host,
    world: Arc<World>,
}

impl Scene {
    /// `pool-linux` of [`Setup`], which keeps one Docker runner.
    async fn on_the_built_in_host(what: What, during: During) -> Result<Self> {
        Self::with_pool("pool-linux", "", what, during).await
    }

    /// `pool-gl`, which keeps one Docker runner registered with a GitLab.
    async fn with_a_gitlab_runner(what: What, during: During) -> Result<Self> {
        let mut setup = gitlab_lifecycle_tests::one_docker_runner().await?;
        let world = arm(&mut setup, "pool-gl", what, during).await?;
        Ok(Self {
            host: Host::BuiltIn(Box::new(setup)),
            world,
        })
    }

    /// `pool-mac`, which keeps one Tart runner registered with the stand-in
    /// Bitbucket, and the runners that holds. Never deleted by the API, which
    /// refuses a Bitbucket runner that has not saved its registration yet.
    async fn with_a_bitbucket_runner(
        extra: &str,
        what: What,
        during: During,
    ) -> Result<(Self, BitbucketRunners)> {
        let mut setup = Setup::new(
            &format!(
                "UPDATE runner_pools SET desired_count=0 WHERE id<>'pool-mac';
                 INSERT INTO bitbucket_connections (id,name,workspace,workspace_uuid,access_token_key,created_at,updated_at)
                   VALUES ('bb','bb','acme','{{22222222-2222-4222-8222-222222222222}}','bitbucket.bb.access_token',1,1);
                 INSERT INTO runner_pool_bitbucket_connections (pool_id,connection_id,created_at)
                   VALUES ('pool-mac','bb',1);
                 {extra}"
            ),
            tart_lane::SLOT_WATCH_INTERVAL,
        )
        .await?;
        sqlx::query("INSERT INTO runtime_secrets (key,value,updated_at) VALUES ('bitbucket.bb.access_token',?,1)")
            .bind(setup.app.vault.seal("fake-bitbucket-token")?)
            .execute(&setup.app.database)
            .await?;
        let (url, held) = bitbucket().await?;
        setup.app.bitbucket = BitbucketClient::with_base_url(&url)?;
        setup.manager.tart_gate.add_permits(100);
        let world = arm_with(&mut setup, "pool-mac", what, during, false).await?;
        let scene = Self {
            host: Host::BuiltIn(Box::new(setup)),
            world,
        };
        Ok((scene, held))
    }

    /// `pool-linux` in `persistent` mode.
    async fn with_a_persistent_runner(what: What, during: During) -> Result<Self> {
        Self::with_pool(
            "pool-linux",
            "UPDATE runner_pools SET ephemeral=0,mode='persistent' WHERE id='pool-linux';",
            what,
            during,
        )
        .await
    }

    /// `pool-mac` of [`Setup`], which keeps one Tart runner.
    async fn with_a_tart_runner(what: What, during: During) -> Result<Self> {
        let scene = Self::with_pool("pool-mac", "", what, during).await?;
        scene.world.manager.tart_gate.add_permits(100);
        Ok(scene)
    }

    /// `pool` of [`Setup`] on the built-in host, the only one that wants a
    /// runner, after `extra` (SQL).
    async fn with_pool(
        pool: &'static str,
        extra: &str,
        what: What,
        during: During,
    ) -> Result<Self> {
        let mut setup = Setup::new(
            &format!("UPDATE runner_pools SET desired_count=0 WHERE id<>'{pool}'; {extra}"),
            tart_lane::SLOT_WATCH_INTERVAL,
        )
        .await?;
        let world = arm(&mut setup, pool, what, during).await?;
        Ok(Self {
            host: Host::BuiltIn(Box::new(setup)),
            world,
        })
    }

    /// `pool-gh` of [`Fleet::github`], which keeps one Docker runner.
    async fn on_a_machine(what: What, during: During) -> Result<Self> {
        Self::on_a_machine_with("", what, during).await
    }

    /// The same pool in `persistent` mode, which its machine can run too.
    async fn with_a_persistent_runner_on_a_machine(what: What, during: During) -> Result<Self> {
        Self::on_a_machine_with(
            "UPDATE runner_pools SET ephemeral=0,mode='persistent' WHERE id='pool-gh';
             UPDATE pool_execution_profiles SET mode='persistent' WHERE pool_id='pool-gh';
             UPDATE host_backends SET capabilities_json=replace(capabilities_json,'ephemeral','persistent');",
            what,
            during,
        )
        .await
    }

    /// `pool-gh` on its machine, after `extra` (SQL).
    async fn on_a_machine_with(extra: &str, what: What, during: During) -> Result<Self> {
        let mut fleet = Fleet::github().await?;
        idle_eviction_tests::sql(&fleet.setup.app.database, extra).await?;
        let world = arm(&mut fleet.setup, "pool-gh", what, during).await?;
        Ok(Self {
            host: Host::Machine {
                fleet: Box::new(fleet),
                containers: Mutex::default(),
            },
            world,
        })
    }

    fn app(&self) -> &Reconciler {
        match &self.host {
            Host::BuiltIn(setup) => &setup.app,
            Host::Machine { fleet, .. } => &fleet.setup.app,
        }
    }

    /// One pass, and then what the containers and the machine do by themselves.
    async fn pass(&self) -> Result<()> {
        match &self.host {
            Host::BuiltIn(setup) => {
                tokio::time::timeout(PASS_LIMIT, run_pass(&setup.app)).await?;
                setup.tart_start_ended().await?;
                self.runners_connect(setup)
            }
            Host::Machine { fleet, containers } => {
                fleet.pass().await?;
                self.agent_answers(fleet, containers).await
            }
        }
    }

    /// What the runners in the built-in host's containers do once they run: a
    /// persistent one registers itself with the token it was given, and one
    /// whose registration was removed exits.
    fn runners_connect(&self, setup: &Setup) -> Result<()> {
        for body in setup.manager.bodies() {
            let (Some(runner), Some(name)) = (body["runnerId"].as_str(), body["name"].as_str())
            else {
                bail!("a runner start without its runner");
            };
            let runs = lock(&setup.manager.running).iter().any(|listed| {
                listed["labels"]["io.gridops.runner-id"] == runner && listed["state"] == "running"
            });
            let known = self
                .world
                .ever_registered()
                .iter()
                .any(|(_, registered)| registered == name);
            let late = self.world.registers_late.load(Ordering::SeqCst);
            if runs && !known && !late && body["registrationToken"].is_string() {
                lock(&self.world.self_registered).push(name.to_owned());
            }
            if self.world.deregistered(name) {
                setup.manager.exit(runner, None);
            }
        }
        Ok(())
    }

    /// The machine's agent carries out every command it has not answered yet.
    async fn agent_answers(
        &self,
        fleet: &Fleet,
        containers: &Mutex<BTreeSet<String>>,
    ) -> Result<()> {
        // A persistent runner registers itself some seconds after its container
        // started, if that is still there.
        let late = self.world.registers_late.load(Ordering::SeqCst);
        for (runner, name) in std::mem::take(&mut *lock(&self.world.connecting)) {
            if lock(containers).contains(&runner) && !late {
                lock(&self.world.self_registered).push(name);
            }
        }
        let commands: Vec<(String, String, String, String, Option<String>)> = sqlx::query_as(
            "SELECT c.id,c.kind,c.placement_id,p.workload_id,r.name
               FROM host_commands c JOIN workload_placements p ON p.id=c.placement_id
               LEFT JOIN runners r ON r.id=p.workload_id
              WHERE c.state='pending' ORDER BY c.cursor",
        )
        .fetch_all(&self.app().database)
        .await?;
        for (command, kind, placement, runner, name) in commands {
            let placement = placement.parse()?;
            fleet.pin(Some(command));
            match kind.as_str() {
                "prepare_environment" => {
                    self.world.reached(During::Preparation).await;
                    fleet.prepared(placement).await?;
                }
                "start_runner" => {
                    self.world.reached(During::ContainerStart).await;
                    let persistent: bool = sqlx::query_scalar(
                        "SELECT EXISTS (SELECT 1 FROM runners WHERE id=? AND ephemeral=0)",
                    )
                    .bind(&runner)
                    .fetch_one(&self.app().database)
                    .await?;
                    if let Some(name) = name.filter(|_| persistent) {
                        lock(&self.world.connecting).push((runner.clone(), name));
                    }
                    lock(containers).insert(runner);
                    fleet.started(placement).await?;
                }
                "inspect" => {
                    let there = lock(containers).contains(&runner)
                        && !name.is_some_and(|name| self.world.deregistered(&name));
                    let outcome = if there {
                        CommandOutcome::Succeeded {
                            evidence: Box::new(SuccessEvidence::Inspected {
                                local_identity: Some(Fleet::container()?),
                            }),
                        }
                    } else {
                        CommandOutcome::Failed {
                            code: FailureCode::ResourceUnavailable,
                            retryable: false,
                            diagnostic: None,
                        }
                    };
                    fleet.answer(placement, "inspect", outcome).await?;
                }
                "cleanup" => {
                    lock(containers).remove(&runner);
                    fleet.cleaned(placement).await?;
                }
                other => bail!("the stand-in agent does not know {other}"),
            }
            fleet.pin(None);
        }
        Ok(())
    }

    /// Passes until the first start has reached the call the deletion waits
    /// for; the start itself goes on to its end.
    async fn start(&self) -> Result<Start> {
        for _ in 0..5 {
            self.pass().await?;
            if lock(&self.world.armed).is_none() {
                self.world.deletion_ended().await;
            }
            if let Some(start) = self.world.started()? {
                return Ok(start);
            }
        }
        bail!("no start reached {:?}", self.world.during)
    }

    /// Deletes the runner of `start`, whose start was not disturbed.
    async fn delete_after(&self, start: &mut Start) -> Result<()> {
        start.deletion = match &self.world.api {
            Some(api) => {
                api.delete(What::Runner, self.world.pool, &start.runner)
                    .await?
            }
            None => delete(self.app(), What::Runner, self.world.pool, &start.runner).await?,
        };
        Ok(())
    }

    fn api(&self) -> Result<&Api> {
        self.world
            .api
            .as_ref()
            .context("this test needs GRIDOPS_TEST_API_BIN, the path of a built gridops-api")
    }

    /// As [`Scene::start`], but the API starts the runner, not a pass.
    async fn start_by_the_api(&self) -> Result<Start> {
        self.api()?.reconcile(self.world.pool).await?;
        self.world
            .started()?
            .with_context(|| format!("the API's start did not reach {:?}", self.world.during))
    }

    fn left(&self, start: &Start) -> Left {
        let containers = match &self.host {
            Host::BuiltIn(setup) => lock(&setup.manager.running)
                .iter()
                .filter(|listed| listed["labels"]["io.gridops.runner-id"] == start.runner.as_str())
                .count(),
            Host::Machine { containers, .. } => {
                usize::from(lock(containers).contains(&start.runner))
            }
        };
        Left {
            containers,
            registrations: self
                .world
                .registered()
                .iter()
                .filter(|(_, name)| *name == start.name)
                .count(),
        }
    }

    /// What is left of the runner right after its start ended, and after two
    /// passes at each of [`LOOKS`], by the simulated minutes gone by.
    async fn watch(&self, start: &Start) -> Result<Vec<(i64, Left)>> {
        let mut seen = vec![(0, self.left(start))];
        let mut gone_by = 0;
        for minutes in LOOKS {
            later(&self.app().database, minutes - gone_by).await?;
            gone_by = minutes;
            for _ in 0..2 {
                self.pass().await?;
            }
            seen.push((minutes, self.left(start)));
        }
        Ok(seen)
    }

    /// The runner's row: its status, whether it is deleted, and whether it has
    /// a container; `None` when there is no row.
    async fn row(&self, start: &Start) -> Result<Option<(String, bool, bool)>> {
        Ok(sqlx::query_as(
            "SELECT status,deleted_at IS NOT NULL,container_id IS NOT NULL FROM runners WHERE id=?",
        )
        .bind(&start.runner)
        .fetch_optional(&self.app().database)
        .await?)
    }

    async fn pool_exists(&self) -> Result<bool> {
        Ok(
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM runner_pools WHERE id=?)")
                .bind(self.world.pool)
                .fetch_one(&self.app().database)
                .await?,
        )
    }

    async fn finish(self) -> Result<()> {
        match self.host {
            Host::BuiltIn(setup) => setup.finish().await,
            Host::Machine { fleet, .. } => fleet.finish().await,
        }
    }
}

/// Puts the proxies between `setup`'s reconciler and its stand-ins, with the
/// deletion of `pool`, or of its runner, waiting for the start.
async fn arm(
    setup: &mut Setup,
    pool: &'static str,
    what: What,
    during: During,
) -> Result<Arc<World>> {
    arm_with(setup, pool, what, during, true).await
}

/// As [`arm`]; without `with_the_api` it never deletes through the API, even if
/// a built one is given.
async fn arm_with(
    setup: &mut Setup,
    pool: &'static str,
    what: What,
    during: During,
    with_the_api: bool,
) -> Result<Arc<World>> {
    let shared = SharedWorld::default();
    let github = proxy(setup.app.config.github_api_url(), Arc::clone(&shared)).await?;
    let manager = proxy(setup.app.config.manager_url(), Arc::clone(&shared)).await?;
    setup.app.config = setup
        .app
        .config
        .with_github_api_url(github)
        .with_manager(manager, "manager-token");
    setup.app.github = GitHubClient::new(setup.app.config.clone())?;
    let world = Arc::new(World {
        what,
        during,
        pool,
        manager: Arc::clone(&setup.manager),
        registrations: Arc::clone(&setup.github_registrations),
        removals: Arc::clone(&setup.github_removals),
        self_registered: Mutex::default(),
        connecting: Mutex::default(),
        registers_at_the_last_moment: AtomicBool::default(),
        registers_late: AtomicBool::default(),
        renews_the_note: AtomicBool::default(),
        github_removals_fail: AtomicBool::default(),
        loses_the_answer: AtomicBool::default(),
        api: if with_the_api {
            Api::from_env(&setup.app).await?
        } else {
            None
        },
        armed: Mutex::new(Some(setup.app.clone())),
        start: Mutex::default(),
        overlaps: AtomicBool::default(),
        overtaken: AtomicBool::default(),
        asked: tokio::sync::Notify::new(),
        database: setup.app.database.clone(),
    });
    if shared.set(Arc::clone(&world)).is_err() {
        bail!("the proxies have a world already");
    }
    Ok(world)
}

/// The runners the stand-in Bitbucket holds, by UUID.
type BitbucketRunners = Arc<Mutex<Vec<String>>>;

/// A stand-in Bitbucket that registers and removes runners: its address.
async fn bitbucket() -> Result<(String, BitbucketRunners)> {
    use axum::{Json, Router, extract::Path as Segment, routing};
    let held = BitbucketRunners::default();
    let (registering, removing) = (Arc::clone(&held), Arc::clone(&held));
    let app = Router::new()
        .route(
            "/workspaces/acme/pipelines-config/runners",
            routing::post(move |Json(body): Json<Value>| async move {
                let uuid = format!("{{{}}}", uuid::Uuid::new_v4());
                lock(&registering).push(uuid.clone());
                Json(json!({
                    "uuid": uuid, "name": body["name"],
                    "oauth_client": { "id": "fake-client", "secret": "fake-secret" },
                }))
            }),
        )
        .route(
            "/workspaces/acme/pipelines-config/runners/{uuid}",
            routing::delete(move |Segment(uuid): Segment<String>| async move {
                lock(&removing).retain(|held| *held != uuid);
                Status::NO_CONTENT
            }),
        );
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
    let url = format!("http://{}/", listener.local_addr()?);
    tokio::spawn(async move { axum::serve(listener, app).await });
    Ok((url, held))
}

/// Lets `minutes` pass for everything recorded about pools, runners, their
/// placements and the removals put off: their times move into the past.
async fn later(database: &SqlitePool, minutes: i64) -> Result<()> {
    let columns: Vec<(String, String)> = sqlx::query_as(
        r"SELECT t.name,c.name FROM sqlite_master t JOIN pragma_table_info(t.name) c
           WHERE t.type='table' AND c.name LIKE '%\_at' ESCAPE '\'
             AND (t.name LIKE 'runner%' OR t.name='github_runner_cleanup'
                  OR (t.name='workload_placements' AND c.name='updated_at'))",
    )
    .fetch_all(database)
    .await?;
    for (table, column) in columns {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE {table} SET {column}={column}-{} WHERE typeof({column})='integer'",
            minutes * MINUTE
        )))
        .execute(database)
        .await?;
    }
    Ok(())
}

/// The simulated minutes after which nothing was left, for good.
fn gone_after(seen: &[(i64, Left)]) -> Option<i64> {
    let last_left = seen.iter().rposition(|(_, left)| *left != NOTHING);
    seen.get(last_left.map_or(0, |index| index + 1))
        .map(|(minutes, _)| *minutes)
}

/// What came of a deletion during a start.
#[derive(Debug)]
#[allow(dead_code, reason = "all of it is shown when an assertion fails")]
struct After {
    what: What,
    during: During,
    /// The runner's row (status, deleted, has a container) when the start had
    /// ended.
    row: Option<(String, bool, bool)>,
    /// What was left, by simulated minutes.
    seen: Vec<(i64, Left)>,
}

/// The deletion was done during `start`; what is left of the runner from then on.
async fn after_the_deletion(scene: Scene, start: &Start) -> Result<After> {
    assert_eq!(start.deletion, Deletion::Done);
    let row = scene.row(start).await?;
    let seen = scene.watch(start).await?;
    let deleted = match scene.world.what {
        What::Pool => !scene.pool_exists().await?,
        _ => scene
            .row(start)
            .await?
            .is_none_or(|(_, deleted, _)| deleted),
    };
    assert!(deleted, "it was not deleted in the first place");
    let after = After {
        what: scene.world.what,
        during: scene.world.during,
        row,
        seen,
    };
    scene.finish().await?;
    Ok(after)
}

/// Nothing is left at the last look, in any of the cases.
fn assert_clean(cases: &[After]) {
    let left = cases
        .iter()
        .filter(|after| after.seen.last().map(|(_, left)| *left) != Some(NOTHING))
        .collect::<Vec<_>>();
    assert!(
        left.is_empty(),
        "{} of {} cases left something: {left:?}",
        left.len(),
        cases.len()
    );
}

/// The deletion was done during the start, and `LOOKS` later nothing is left.
async fn assert_nothing_is_left(scene: Scene) -> Result<Vec<(i64, Left)>> {
    let start = scene.start().await?;
    let after = after_the_deletion(scene, &start).await?;
    assert_clean(std::slice::from_ref(&after));
    Ok(after.seen)
}

/// Without a deletion the started runner keeps one container and one
/// registration, and no other is started.
async fn assert_one_of_each_stays(scene: Scene, start: &Start) -> Result<()> {
    let seen = scene.watch(start).await?;
    let what = format!(
        "{} during {:?}: {seen:?}",
        scene.world.pool, scene.world.during
    );
    // The runner on a machine may not have a container yet in the first look.
    assert!(
        seen.iter().skip(1).all(|(_, left)| *left == ONE_OF_EACH),
        "{what}"
    );
    assert_eq!(start.deletion, Deletion::NotAsked, "{what}");
    assert_eq!(scene.world.ever_registered().len(), 1, "{what}");
    scene.finish().await
}

// ---------------------------------------------------------------------------
// Without a deletion
// ---------------------------------------------------------------------------

/// The control for the tests below: the same set-ups, with nothing deleted,
/// leave the runner with one container and one registration, for as long as the
/// tests look. The API's own start has its control in its test.
#[tokio::test]
async fn without_a_deletion_the_started_runner_keeps_one_container_and_one_registration()
-> Result<()> {
    for during in [During::Registration, During::ContainerStart] {
        for scene in [
            Scene::on_the_built_in_host(What::Nothing, during).await?,
            Scene::with_a_persistent_runner(What::Nothing, during).await?,
            Scene::with_a_tart_runner(What::Nothing, during).await?,
            Scene::on_a_machine(What::Nothing, during).await?,
            Scene::with_a_persistent_runner_on_a_machine(What::Nothing, during).await?,
        ] {
            let start = scene.start().await?;
            assert_one_of_each_stays(scene, &start).await?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// On the built-in host
// ---------------------------------------------------------------------------

/// The deletion finds neither a container nor a registration to remove. The
/// start sees that its row is gone once GitHub has answered: it makes no
/// container, and has the registration removed.
#[tokio::test]
async fn a_pool_deleted_while_github_registers_its_runner_leaves_nothing_on_the_built_in_host()
-> Result<()> {
    assert_nothing_is_left(Scene::on_the_built_in_host(What::Pool, During::Registration).await?)
        .await?;
    Ok(())
}

/// As for the pool; the row stays, marked deleted.
#[tokio::test]
async fn a_runner_deleted_while_github_registers_it_leaves_nothing_on_the_built_in_host()
-> Result<()> {
    assert_nothing_is_left(Scene::on_the_built_in_host(What::Runner, During::Registration).await?)
        .await?;
    Ok(())
}

/// A deletion that comes later in the start finds the registration on the row
/// and removes it. The container is made all the same, and the start removes it
/// when it sees that the row is gone: nothing is left once the start has ended,
/// and the row is not back in service.
#[tokio::test]
async fn an_ephemeral_runner_deleted_while_its_container_is_made_leaves_nothing() -> Result<()> {
    for what in [What::Pool, What::Runner] {
        let scene = Scene::on_the_built_in_host(what, During::ContainerStart).await?;
        let start = scene.start().await?;
        let after = after_the_deletion(scene, &start).await?;
        assert!(
            after.seen.iter().all(|(_, left)| *left == NOTHING),
            "{after:?}"
        );
        let row = (what == What::Runner).then(|| ("deleted".to_owned(), true, false));
        assert_eq!(after.row, row, "{what:?}");
    }
    Ok(())
}

/// A deletion of `what` that the start has overtaken: see [`World::overlaps`].
/// With `at_the_last_moment` the runner registers itself just before its
/// container goes, and not before. On a slow machine the deletion may stop
/// waiting for GitHub before the start is that far: then once more.
async fn overtaken_deletion(what: What, at_the_last_moment: bool) -> Result<(Scene, Start)> {
    for _ in 0..5 {
        let scene = Scene::with_a_persistent_runner(what, During::ContainerStart).await?;
        let world = Arc::clone(&scene.world);
        world.overlaps.store(true, Ordering::SeqCst);
        world
            .registers_at_the_last_moment
            .store(at_the_last_moment, Ordering::SeqCst);
        world
            .registers_late
            .store(at_the_last_moment, Ordering::SeqCst);
        let start = scene.start().await?;
        world.registers_late.store(false, Ordering::SeqCst);
        if world.overtaken.load(Ordering::SeqCst) {
            if at_the_last_moment {
                assert_eq!(world.ever_registered().len(), 1, "the set-up: {what:?}");
            }
            return Ok((scene, start));
        }
        scene.finish().await?;
    }
    bail!("the start never overtook the deletion")
}

/// The deletion reads the runner's row before the start saves its container, and
/// marks the row deleted after. The start finds its row still there, and what
/// the deletion read says there is no container: the deletion has to look at the
/// row again. Or the runner registers itself after that second look too, just
/// before its container goes: a pass has to find the registration.
#[tokio::test]
async fn a_deletion_that_a_start_overtakes_leaves_nothing() -> Result<()> {
    let mut cases = Vec::new();
    for at_the_last_moment in [false, true] {
        for what in [What::Pool, What::Runner] {
            let (scene, start) = overtaken_deletion(what, at_the_last_moment).await?;
            cases.push(after_the_deletion(scene, &start).await?);
        }
    }
    assert_clean(&cases);
    Ok(())
}

/// The manager can't remove the container when the start undoes itself. The
/// runner registers and runs on until the next pass, which removes both.
#[tokio::test]
async fn a_container_that_could_not_be_removed_goes_with_the_next_pass() -> Result<()> {
    let scene = Scene::with_a_persistent_runner(What::Runner, During::ContainerStart).await?;
    let manager = Arc::clone(&scene.world.manager);
    manager.removal_fails.store(true, Ordering::SeqCst);
    let start = scene.start().await?;
    assert_eq!(scene.left(&start), ONE_OF_EACH);
    manager.removal_fails.store(false, Ordering::SeqCst);
    let after = after_the_deletion(scene, &start).await?;
    assert_eq!(gone_after(&after.seen), Some(0), "{after:?}");
    Ok(())
}

/// The manager still can't remove it minutes later, and the runner takes longer
/// than that to register itself. As long as it may still do so, looking for its
/// registration and finding none is not the end of it.
#[tokio::test]
async fn a_container_that_stays_is_not_forgotten_before_its_runner_has_registered() -> Result<()> {
    let scene = Scene::with_a_persistent_runner(What::Runner, During::ContainerStart).await?;
    let world = Arc::clone(&scene.world);
    world.manager.removal_fails.store(true, Ordering::SeqCst);
    world.registers_late.store(true, Ordering::SeqCst);
    let start = scene.start().await?;
    for _ in 0..3 {
        later(&scene.app().database, 5).await?;
        scene.pass().await?;
    }
    let noted: String = sqlx::query_scalar("SELECT last_error FROM github_runner_cleanup")
        .fetch_one(&scene.app().database)
        .await?;
    assert!(noted.contains(REMOVAL_REFUSED), "{noted}");
    world.registers_late.store(false, Ordering::SeqCst);
    scene.pass().await?;
    assert_eq!(scene.left(&start), ONE_OF_EACH, "the set-up");
    world.manager.removal_fails.store(false, Ordering::SeqCst);
    assert_clean(&[after_the_deletion(scene, &start).await?]);
    Ok(())
}

/// A pass looks for the registration and GitHub finds none. Before its answer
/// arrives, the runner registers itself and the deletion notes that somebody has
/// to look again: that note must outlive the answer (#480).
#[tokio::test]
async fn a_note_renewed_while_github_answers_is_not_forgotten() -> Result<()> {
    let scene = Scene::with_a_persistent_runner(What::Runner, During::ContainerStart).await?;
    let world = Arc::clone(&scene.world);
    world.registers_late.store(true, Ordering::SeqCst);
    let start = scene.start().await?;
    // As its deletion leaves it: noted, and not yet looked for again.
    sqlx::query(
        "INSERT OR IGNORE INTO github_runner_cleanup (id,installation_id,target_owner,runner_name,
           next_attempt_at,created_at,updated_at)
         SELECT r.id,p.installation_id,i.account_login,r.name,1,1,1 FROM runners r
           JOIN runner_pools p ON p.id=r.pool_id JOIN installations i ON i.id=p.installation_id
          WHERE r.id=?",
    )
    .bind(&start.runner)
    .execute(&scene.app().database)
    .await?;
    world.renews_the_note.store(true, Ordering::SeqCst);
    scene.pass().await?;
    assert!(!world.renews_the_note.load(Ordering::SeqCst), "the set-up");
    assert_eq!(world.ever_registered().len(), 1, "the set-up");
    assert_clean(&[after_the_deletion(scene, &start).await?]);
    Ok(())
}

/// Its registration is found and removed, which ends the retries: why the
/// container stayed is in the log.
#[tokio::test]
async fn a_container_that_stays_when_its_registration_goes_is_logged() -> Result<()> {
    let scene = Scene::with_a_persistent_runner(What::Runner, During::ContainerStart).await?;
    let manager = Arc::clone(&scene.world.manager);
    manager.removal_fails.store(true, Ordering::SeqCst);
    let start = scene.start().await?;
    assert_eq!(scene.left(&start), ONE_OF_EACH, "the set-up");
    let (logs, capturing) = gitlab_lifecycle_tests::Logs::capture();
    scene.pass().await?;
    drop(capturing);
    assert_eq!(
        scene.left(&start),
        Left {
            containers: 1,
            registrations: 0
        }
    );
    assert!(logs.text().contains(REMOVAL_REFUSED), "{}", logs.text());
    manager.removal_fails.store(false, Ordering::SeqCst);
    assert_clean(&[after_the_deletion(scene, &start).await?]);
    Ok(())
}

/// GitHub can't remove the registration of a persistent runner whose job has
/// told its id: the removal is tried again, also for a runner on a machine, whose
/// row has no container.
#[tokio::test]
async fn a_known_registration_github_could_not_remove_is_tried_again() -> Result<()> {
    for scene in [
        Scene::with_a_persistent_runner(What::Nothing, During::ContainerStart).await?,
        Scene::with_a_persistent_runner_on_a_machine(What::Nothing, During::ContainerStart).await?,
    ] {
        let world = Arc::clone(&scene.world);
        let mut start = scene.start().await?;
        scene.pass().await?;
        let [(id, _)] = world.registered()[..] else {
            bail!("{}: expected one registration", world.pool);
        };
        idle_eviction_tests::sql(
            &scene.app().database,
            &format!("UPDATE runners SET github_runner_id={id}"),
        )
        .await?;
        world.github_removals_fail.store(true, Ordering::SeqCst);
        scene.delete_after(&mut start).await?;
        assert_eq!(scene.left(&start).registrations, 1, "the set-up");
        world.github_removals_fail.store(false, Ordering::SeqCst);
        assert_clean(&[after_the_deletion(scene, &start).await?]);
    }
    Ok(())
}

/// The database can't be written to when the start wants to have its
/// registration removed. Nothing else knows of that, so it goes at once.
#[tokio::test]
async fn a_registration_whose_removal_cannot_be_noted_is_removed_at_once() -> Result<()> {
    let scene = Scene::with_pool(
        "pool-linux",
        "CREATE TRIGGER busy BEFORE INSERT ON github_runner_cleanup
           BEGIN SELECT RAISE(ABORT,'database is locked'); END;",
        What::Runner,
        During::Registration,
    )
    .await?;
    let start = scene.start().await?;
    assert_eq!(start.deletion, Deletion::Done);
    assert_eq!(scene.world.ever_registered().len(), 1, "the set-up");
    assert_eq!(scene.left(&start), NOTHING);
    scene.finish().await
}

/// GitHub registers a runner that is deleted meanwhile, its answer is lost, and
/// the start can't even write that it failed: it still sees that its runner is
/// gone, and has the registration looked for by name.
#[tokio::test]
async fn a_failed_start_that_cannot_say_so_still_undoes_itself() -> Result<()> {
    let scene = Scene::on_the_built_in_host(What::Runner, During::Registration).await?;
    let database = &scene.app().database;
    scene.world.loses_the_answer.store(true, Ordering::SeqCst);
    // Only what writes a failure's reason fails, as if the lock came just then.
    let rename = "ALTER TABLE runners RENAME COLUMN";
    idle_eviction_tests::sql(database, &format!("{rename} failure_reason TO hidden")).await?;
    let start = scene.start().await?;
    assert_eq!(scene.left(&start).registrations, 1, "the set-up");
    idle_eviction_tests::sql(database, &format!("{rename} hidden TO failure_reason")).await?;
    scene.world.loses_the_answer.store(false, Ordering::SeqCst);
    assert_clean(&[after_the_deletion(scene, &start).await?]);
    Ok(())
}

/// The ordinary deletion of a persistent runner that has registered: the
/// deletion finds the registration by name and removes it, and nothing looks for
/// it again.
#[tokio::test]
async fn a_registered_persistent_runner_is_deleted_without_a_second_look() -> Result<()> {
    for scene in [
        Scene::with_a_persistent_runner(What::Nothing, During::ContainerStart).await?,
        Scene::with_a_persistent_runner_on_a_machine(What::Nothing, During::ContainerStart).await?,
    ] {
        let pool = scene.world.pool;
        let mut start = scene.start().await?;
        scene.pass().await?;
        assert_eq!(scene.left(&start), ONE_OF_EACH, "{pool}: the set-up");
        scene.delete_after(&mut start).await?;
        assert_eq!(scene.left(&start).registrations, 0, "{pool}");
        for _ in 0..4 {
            scene.pass().await?;
        }
        assert_eq!(scene.left(&start), NOTHING, "{pool}");
        let looks: i64 = sqlx::query_scalar(
            "SELECT (SELECT COUNT(*) FROM github_runner_cleanup)
                  + (SELECT COUNT(*) FROM audit_events WHERE action='runner.github_cleanup_completed')",
        )
        .fetch_one(&scene.app().database)
        .await?;
        assert_eq!(looks, 0, "{pool}");
        scene.finish().await?;
    }
    Ok(())
}

/// GitLab's registration is made before the container and saved with it, so the
/// deletion doesn't know of it. The start removes both itself, without waiting
/// for the sweep of GitLab runners nobody has.
#[tokio::test]
async fn a_gitlab_runner_deleted_while_its_container_is_made_leaves_nothing() -> Result<()> {
    for what in [What::Pool, What::Runner] {
        let scene = Scene::with_a_gitlab_runner(what, During::ContainerStart).await?;
        let start = scene.start().await?;
        assert_eq!(start.deletion, Deletion::Done);
        let Host::BuiltIn(setup) = &scene.host else {
            bail!("a GitLab runner on the built-in host");
        };
        let registered = gitlab_lifecycle_tests::registered(setup)?;
        assert_eq!(
            (scene.left(&start).containers, registered),
            (0, 0),
            "{what:?}: containers and GitLab registrations"
        );
        scene.finish().await?;
    }
    Ok(())
}

/// Bitbucket's too: nothing else would ever remove it.
#[tokio::test]
async fn a_bitbucket_runner_deleted_while_its_vm_is_made_leaves_nothing() -> Result<()> {
    for what in [What::Pool, What::Runner] {
        let (scene, held) =
            Scene::with_a_bitbucket_runner("", what, During::ContainerStart).await?;
        let start = scene.start().await?;
        assert_eq!(start.deletion, Deletion::Done);
        assert_eq!(scene.left(&start).containers, 0, "{what:?}");
        assert_eq!(*lock(&held), Vec::<String>::new(), "{what:?}");
        scene.finish().await?;
    }
    Ok(())
}

/// A start whose write to the database fails after Bitbucket has registered its
/// runner removes the registration, since its row never names it: before the VM
/// is made, and after.
#[tokio::test]
async fn a_start_that_cannot_write_its_row_leaves_no_bitbucket_registration() -> Result<()> {
    for column in ["github_runner_id", "container_id"] {
        let (scene, held) = Scene::with_a_bitbucket_runner(
            &format!(
                "CREATE TRIGGER busy BEFORE UPDATE OF {column} ON runners
                   BEGIN SELECT RAISE(ABORT,'database is locked'); END;"
            ),
            What::Nothing,
            During::ContainerStart,
        )
        .await?;
        scene.pass().await?;
        let failed: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM runners WHERE pool_id='pool-mac' AND failure_reason LIKE '%database is locked%'",
        )
        .fetch_one(&scene.app().database)
        .await?;
        assert_eq!(failed, 1, "{column}: the start failed at that write");
        assert_eq!(*lock(&held), Vec::<String>::new(), "{column}");
        assert_eq!(lock(&scene.world.manager.running).len(), 0, "{column}");
        scene.finish().await?;
    }
    Ok(())
}

/// The runner is in service as soon as its container runs, but registers itself
/// a little later: here between the deletion's look for its registration and the
/// removal of its container.
#[tokio::test]
async fn a_persistent_runner_that_registers_while_it_is_deleted_leaves_nothing() -> Result<()> {
    let scene = Scene::with_a_persistent_runner(What::Nothing, During::ContainerStart).await?;
    // A pass alone: the runner has not connected yet.
    tokio::time::timeout(PASS_LIMIT, run_pass(scene.app())).await?;
    let mut start = scene.world.started()?.context("the start")?;
    assert_eq!(
        (scene.row(&start).await?, scene.left(&start).registrations),
        (Some(("online".to_owned(), false, true)), 0)
    );
    scene
        .world
        .registers_at_the_last_moment
        .store(true, Ordering::SeqCst);
    scene.delete_after(&mut start).await?;
    assert_eq!(
        scene.left(&start),
        Left {
            containers: 0,
            registrations: 1
        },
        "the set-up"
    );
    assert_clean(&[after_the_deletion(scene, &start).await?]);
    Ok(())
}

/// A persistent runner registers itself, after its container was made. So the
/// deletion finds no registration at either moment, and a check of the row around
/// the registration alone would not be enough. The start removes the container
/// first: once that is gone, the runner can't register any more.
#[tokio::test]
async fn a_persistent_runner_deleted_during_its_start_leaves_nothing_on_the_built_in_host()
-> Result<()> {
    let mut cases = Vec::new();
    for during in [During::Registration, During::ContainerStart] {
        for what in [What::Pool, What::Runner] {
            let scene = Scene::with_a_persistent_runner(what, during).await?;
            let start = scene.start().await?;
            cases.push(after_the_deletion(scene, &start).await?);
        }
    }
    assert_clean(&cases);
    Ok(())
}

/// The reconciler does not delete a runner whose Tart start it runs itself. The
/// API does, and so does another reconciler.
#[tokio::test]
async fn a_tart_runner_another_process_deletes_during_its_start_leaves_nothing() -> Result<()> {
    let mut cases = Vec::new();
    for during in [During::Registration, During::ContainerStart] {
        for what in [What::Pool, What::Runner] {
            let scene = Scene::with_a_tart_runner(what, during).await?;
            let start = scene.start().await?;
            cases.push(after_the_deletion(scene, &start).await?);
        }
    }
    assert_clean(&cases);
    Ok(())
}

/// The API starts Docker runners itself too, with the same steps.
#[tokio::test]
#[ignore = "needs GRIDOPS_TEST_API_BIN, a built gridops-api; CI runs it"]
async fn a_runner_the_api_starts_leaves_nothing_when_deleted_during_its_start() -> Result<()> {
    let mut cases = Vec::new();
    for during in [During::Registration, During::ContainerStart] {
        let control = Scene::on_the_built_in_host(What::Nothing, during).await?;
        let start = control.start_by_the_api().await?;
        assert_one_of_each_stays(control, &start).await?;
        for what in [What::Pool, What::Runner] {
            let scene = Scene::on_the_built_in_host(what, during).await?;
            let start = scene.start_by_the_api().await?;
            cases.push(after_the_deletion(scene, &start).await?);
        }
    }
    assert_clean(&cases);
    Ok(())
}

// ---------------------------------------------------------------------------
// On a fleet machine
// ---------------------------------------------------------------------------

/// The registration is made after the deletion. The start sees that its row is
/// gone, has the registration removed, and never asks the machine for the runner.
#[tokio::test]
async fn a_runner_deleted_while_github_registers_it_leaves_nothing_on_a_machine() -> Result<()> {
    let seen =
        assert_nothing_is_left(Scene::on_a_machine(What::Runner, During::Registration).await?)
            .await?;
    assert!(
        seen.iter().all(|(_, left)| left.containers == 0),
        "the machine was asked for the runner: {seen:?}"
    );
    Ok(())
}

/// A persistent runner on a machine registers itself too, once its container
/// runs, which may be after the deletion looked for its registration. So it is
/// looked for again once the machine has removed the container.
#[tokio::test]
async fn a_persistent_runner_deleted_during_its_start_leaves_nothing_on_a_machine() -> Result<()> {
    let mut cases = Vec::new();
    for during in [During::Registration, During::ContainerStart] {
        let scene = Scene::with_a_persistent_runner_on_a_machine(What::Runner, during).await?;
        let start = scene.start().await?;
        cases.push(after_the_deletion(scene, &start).await?);
    }
    assert_clean(&cases);
    Ok(())
}

/// The machine has said that the container runs, so the runner is in service, but
/// it registers itself only seconds later. A deletion in between finds nothing to
/// remove, and the container runs until the machine is asked to remove it.
#[tokio::test]
async fn a_persistent_runner_deleted_before_it_registers_leaves_nothing_on_a_machine() -> Result<()>
{
    let scene =
        Scene::with_a_persistent_runner_on_a_machine(What::Nothing, During::ContainerStart).await?;
    let mut start = scene.start().await?;
    let Host::Machine { fleet, .. } = &scene.host else {
        bail!("a runner on a machine");
    };
    // The pass that sees it run; its agent and the runner do nothing yet.
    fleet.pass().await?;
    let status = scene.row(&start).await?.map(|(status, ..)| status);
    assert_eq!(status.as_deref(), Some("online"));
    assert_eq!(scene.left(&start).registrations, 0);
    scene.delete_after(&mut start).await?;
    assert_clean(&[after_the_deletion(scene, &start).await?]);
    Ok(())
}

/// Such a runner on a Mac never registers. Its container was the machine's, so
/// the look for its registration ends without the built-in host's manager, whose
/// own Tart agent is away.
#[tokio::test]
async fn a_look_for_a_machines_runner_does_not_wait_for_the_manager() -> Result<()> {
    let scene =
        Scene::with_a_persistent_runner_on_a_machine(What::Nothing, During::ContainerStart).await?;
    let database = &scene.app().database;
    scene.world.registers_late.store(true, Ordering::SeqCst);
    let mut start = scene.start().await?;
    scene.delete_after(&mut start).await?;
    idle_eviction_tests::sql(database, "UPDATE runners SET provider='tart'").await?;
    scene.world.manager.tart_down.store(true, Ordering::SeqCst);
    for _ in 0..4 {
        scene.pass().await?;
    }
    assert_eq!(scene.left(&start), NOTHING);
    let looks: (i64, i64) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM github_runner_cleanup),
                (SELECT COUNT(*) FROM audit_events WHERE action='runner.github_cleanup_completed')",
    )
    .fetch_one(database)
    .await?;
    assert_eq!(looks, (0, 1), "looks to come, and done");
    scene.finish().await
}

/// The registration made after the deletion is not forgotten when the database
/// can't be written to at that moment: the next attempt removes it.
#[tokio::test]
async fn a_registration_whose_removal_could_not_be_noted_goes_with_the_next_attempt() -> Result<()>
{
    let scene = Scene::on_a_machine_with(
        "CREATE TRIGGER busy BEFORE INSERT ON github_runner_cleanup
           BEGIN SELECT RAISE(ABORT,'database is locked'); END;",
        What::Runner,
        During::Registration,
    )
    .await?;
    let start = scene.start().await?;
    assert_eq!(scene.left(&start).registrations, 1, "the set-up");
    idle_eviction_tests::sql(&scene.app().database, "DROP TRIGGER busy").await?;
    assert_clean(&[after_the_deletion(scene, &start).await?]);
    Ok(())
}

/// Earlier in the start, while the machine prepares the environment, the
/// deletion is seen before the runner is registered: it never is, and the
/// machine is not asked to start it.
#[tokio::test]
async fn a_runner_deleted_while_its_machine_prepares_it_leaves_nothing() -> Result<()> {
    let scene = Scene::on_a_machine(What::Runner, During::Preparation).await?;
    let start = scene.start().await?;
    let world = Arc::clone(&scene.world);
    let after = after_the_deletion(scene, &start).await?;
    assert!(
        after.seen.iter().all(|(_, left)| *left == NOTHING),
        "{after:?}"
    );
    assert!(
        !world
            .ever_registered()
            .iter()
            .any(|(_, name)| *name == start.name),
        "it was registered after its deletion"
    );
    Ok(())
}

/// Later in the start the deletion finds the registration, and the passes that
/// follow the placement clean its container up.
#[tokio::test]
async fn a_runner_deleted_while_its_machine_starts_it_leaves_nothing() -> Result<()> {
    let seen =
        assert_nothing_is_left(Scene::on_a_machine(What::Runner, During::ContainerStart).await?)
            .await?;
    assert_eq!(gone_after(&seen), Some(0), "{seen:?}");
    Ok(())
}

/// A pool with a runner on a machine can't be deleted: the request is refused
/// and changes nothing, so the start ends as usual and its runner is accounted
/// for. Scaled to zero, as the refusal says, the pool lets go of it, and the
/// same request then deletes the pool.
#[tokio::test]
async fn a_pool_is_not_deleted_while_a_machine_starts_its_runner_and_leaves_nothing_later()
-> Result<()> {
    for during in [
        During::Preparation,
        During::Registration,
        During::ContainerStart,
    ] {
        let scene = Scene::on_a_machine(What::Pool, during).await?;
        let database = &scene.app().database;
        let start = scene.start().await?;
        assert_eq!(start.deletion, Deletion::Refused, "{during:?}");
        for _ in 0..3 {
            scene.pass().await?;
        }
        assert_eq!(scene.left(&start), ONE_OF_EACH, "{during:?}");
        assert_eq!(
            scene
                .row(&start)
                .await?
                .map(|(status, deleted, _)| (status, deleted)),
            Some(("online".to_owned(), false)),
            "{during:?}"
        );

        sqlx::query("UPDATE runner_pools SET min_count=0,desired_count=0 WHERE id=?")
            .bind(scene.world.pool)
            .execute(database)
            .await?;
        // Past every grace period of a runner that has just connected.
        later(database, 60).await?;
        for _ in 0..4 {
            scene.pass().await?;
        }
        let deletion = match &scene.world.api {
            Some(api) => api.delete(What::Pool, scene.world.pool, "").await?,
            None => delete(scene.app(), What::Pool, scene.world.pool, "").await?,
        };
        assert_eq!(deletion, Deletion::Done, "{during:?}: asked again");
        assert!(!scene.pool_exists().await?);
        scene.pass().await?;
        assert_eq!(scene.left(&start), NOTHING, "{during:?}");
        scene.finish().await?;
    }
    Ok(())
}

/// A pool on machines can be deleted during a start as long as its runner is
/// on none of them. Here the runner's request waits for a machine with room,
/// and goes with the pool, so the machine that gets room is asked for nothing.
/// (Between the runner's row and its request the pool can be deleted too; no
/// call is made there that a test could hold.)
#[tokio::test]
async fn a_pool_deleted_while_its_runner_waits_for_a_machine_leaves_nothing() -> Result<()> {
    let scene = Scene::on_a_machine(What::Pool, During::Registration).await?;
    let database = &scene.app().database;
    sqlx::query("UPDATE host_resource_domains SET cpu_millis=0")
        .execute(database)
        .await?;
    scene.pass().await?;
    let start = scene
        .world
        .delete_the_starting_runner(scene.app())
        .await
        .context("the deletion")?;
    assert_eq!(start.deletion, Deletion::Done);
    sqlx::query("UPDATE host_resource_domains SET cpu_millis=8000")
        .execute(database)
        .await?;
    let seen = scene.watch(&start).await?;
    assert_eq!(gone_after(&seen), Some(0), "{seen:?}");
    assert!(!scene.pool_exists().await?);
    let asked: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM host_commands")
        .fetch_one(database)
        .await?;
    assert_eq!(asked, 0, "the machine was asked for something");
    assert_eq!(scene.world.registrations.accepted().len(), 0);
    scene.finish().await
}
