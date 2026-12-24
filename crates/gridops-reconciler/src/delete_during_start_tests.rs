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
//! lists the registrations it holds, and a runner whose registration was
//! removed exits, since it can't connect.
//!
//! The API deletes pools and runners and has no library to call, so the
//! deletion is made of the same steps from what this crate can reach
//! ([`delete`]). With `GRIDOPS_TEST_API_BIN` set to a built `gridops-api`,
//! the tests start it on their own database and send it the operator's delete
//! request instead.

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Mutex, MutexGuard, PoisonError},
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
    /// GitHub is asked for the runner's registration, and has not made it yet.
    Registration,
    /// The manager, or the machine's agent, is asked to start the registered
    /// runner's container, and has not made it yet.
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
    api: Option<Api>,
    /// Taken by the first start that reaches [`World::during`].
    armed: Mutex<Option<Reconciler>>,
    /// That start, or why its deletion could not be made.
    start: Mutex<Option<Result<Start, String>>>,
}

impl World {
    /// The start has made its call `during`: the deletion runs now, once.
    async fn reached(&self, during: During) {
        if during != self.during {
            return;
        }
        let Some(app) = lock(&self.armed).take() else {
            return;
        };
        let start = self.delete_the_starting_runner(&app).await;
        *lock(&self.start) = Some(start.map_err(|error| format!("{error:#}")));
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

    /// The registrations GitHub holds: id and name.
    fn registered(&self) -> Vec<(usize, String)> {
        let removed = lock(&self.removals).clone();
        self.registrations
            .accepted()
            .into_iter()
            .enumerate()
            // The stand-in numbers them from 1, in order.
            .map(|(index, registration)| (index + 1, registration.name))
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
        self.registrations
            .accepted()
            .iter()
            .any(|registration| registration.name == name)
            && !self.registered().iter().any(|(_, held)| held == name)
    }
}

/// Deletes the pool or the runner with the steps of the API's
/// `resources::pool_deletion::delete_pool` and `runner_action` ("delete"). The
/// pool's own steps are the very functions the API calls. For a runner's it is
/// this crate's [`delete_runner`], the reconciler's version of the API's
/// `delete_runner_resources`: both remove the registration by the id on the row
/// or else by name, then the container if the row has one, then mark the row
/// deleted.
async fn delete(app: &Reconciler, what: What, pool_id: &str, runner_id: &str) -> Result<Deletion> {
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
        if !delete_runner(app, &view, &pool, &runner).await? {
            bail!("the runner was not deleted: {runner:?}");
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
        if method == Verb::POST && path.ends_with("/generate-jitconfig") {
            world.reached(During::Registration).await;
        }
        if method == Verb::POST && path == "/v1/runners" {
            world.reached(During::ContainerStart).await;
        }
        if method == Verb::GET && path.ends_with("/actions/runners") {
            let runners = world
                .registered()
                .into_iter()
                .map(|(id, name)| json!({ "id": id, "name": name, "status": "offline", "busy": false }))
                .collect::<Vec<_>>();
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
        let mut setup = Setup::new(
            "UPDATE runner_pools SET desired_count=0 WHERE id='pool-mac';",
            tart_lane::SLOT_WATCH_INTERVAL,
        )
        .await?;
        let world = arm(&mut setup, "pool-linux", what, during).await?;
        Ok(Self {
            host: Host::BuiltIn(Box::new(setup)),
            world,
        })
    }

    /// `pool-gh` of [`Fleet::github`], which keeps one Docker runner.
    async fn on_a_machine(what: What, during: During) -> Result<Self> {
        let mut fleet = Fleet::github().await?;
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
                for body in setup.manager.bodies() {
                    let (Some(runner), Some(name)) =
                        (body["runnerId"].as_str(), body["name"].as_str())
                    else {
                        bail!("a runner start without its runner: {body}");
                    };
                    if self.world.deregistered(name) {
                        setup.manager.exit(runner, None);
                    }
                }
                Ok(())
            }
            Host::Machine { fleet, containers } => {
                fleet.pass().await?;
                self.agent_answers(fleet, containers).await
            }
        }
    }

    /// The machine's agent carries out every command it has not answered yet.
    async fn agent_answers(
        &self,
        fleet: &Fleet,
        containers: &Mutex<BTreeSet<String>>,
    ) -> Result<()> {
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
                "prepare_environment" => fleet.prepared(placement).await?,
                "start_runner" => {
                    self.world.reached(During::ContainerStart).await;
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
            let start = lock(&self.world.start).clone();
            if let Some(start) = start {
                return start.map_err(|error| anyhow::anyhow!("the deletion failed: {error}"));
            }
        }
        bail!("no start reached {:?}", self.world.during)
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
        api: Api::from_env(&setup.app).await?,
        armed: Mutex::new(Some(setup.app.clone())),
        start: Mutex::default(),
    });
    if shared.set(Arc::clone(&world)).is_err() {
        bail!("the proxies have a world already");
    }
    Ok(world)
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

/// The deletion was done during the start, and `LOOKS` later nothing is left.
async fn assert_nothing_is_left(scene: Scene) -> Result<Vec<(i64, Left)>> {
    let start = scene.start().await?;
    assert_eq!(start.deletion, Deletion::Done);
    let after_start = scene.row(&start).await?;
    let seen = scene.watch(&start).await?;
    let deleted = match scene.world.what {
        What::Pool => !scene.pool_exists().await?,
        _ => scene
            .row(&start)
            .await?
            .is_none_or(|(_, deleted, _)| deleted),
    };
    assert!(deleted, "it was not deleted in the first place");
    assert_eq!(
        seen.last().map(|(_, left)| *left),
        Some(NOTHING),
        "left of the runner whose {:?} was deleted during {:?}, by simulated minutes: {seen:?}; its row (status, deleted, has a container) when the start had ended: {after_start:?}",
        scene.world.what,
        scene.world.during,
    );
    scene.finish().await?;
    Ok(seen)
}

// ---------------------------------------------------------------------------
// Without a deletion
// ---------------------------------------------------------------------------

/// The control for every test below: the same set-ups, with nothing deleted,
/// leave the runner with one container and one registration, for as long as the
/// tests look.
#[tokio::test]
async fn without_a_deletion_the_started_runner_keeps_one_container_and_one_registration()
-> Result<()> {
    for during in [During::Registration, During::ContainerStart] {
        for scene in [
            Scene::on_the_built_in_host(What::Nothing, during).await?,
            Scene::on_a_machine(What::Nothing, during).await?,
        ] {
            let start = scene.start().await?;
            let seen = scene.watch(&start).await?;
            // The machine's runner may not have a container yet in the first.
            assert!(
                seen.iter().skip(1).all(|(_, left)| *left == ONE_OF_EACH),
                "{during:?}: {seen:?}"
            );
            assert_eq!(start.deletion, Deletion::NotAsked);
            assert_eq!(
                scene.world.registrations.accepted().len(),
                1,
                "no other runner was started"
            );
            scene.finish().await?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// On the built-in host
// ---------------------------------------------------------------------------

/// The deletion finds neither a container nor a registration to remove; the
/// start then makes both.
#[tokio::test]
#[ignore = "#412: the start goes on after its pool is gone and leaves its container and registration"]
async fn a_pool_deleted_while_github_registers_its_runner_leaves_nothing_on_the_built_in_host()
-> Result<()> {
    assert_nothing_is_left(Scene::on_the_built_in_host(What::Pool, During::Registration).await?)
        .await?;
    Ok(())
}

/// As for the pool: the row stays, marked deleted, but nothing looks at it.
#[tokio::test]
#[ignore = "#412: the start goes on after its runner is deleted and leaves its container and registration"]
async fn a_runner_deleted_while_github_registers_it_leaves_nothing_on_the_built_in_host()
-> Result<()> {
    assert_nothing_is_left(Scene::on_the_built_in_host(What::Runner, During::Registration).await?)
        .await?;
    Ok(())
}

/// A deletion that comes later in the start finds the registration on the row
/// and removes it. The container is made all the same, but its runner can't
/// connect and exits, and the clean-up of containers no runner row accounts
/// for, which takes stopped ones only, removes it on the next pass.
#[tokio::test]
async fn a_deletion_while_the_manager_makes_the_container_is_cleaned_up_once_the_runner_exits()
-> Result<()> {
    for what in [What::Pool, What::Runner] {
        let seen = assert_nothing_is_left(
            Scene::on_the_built_in_host(what, During::ContainerStart).await?,
        )
        .await?;
        assert_eq!(
            seen.first().map(|(_, left)| *left),
            Some(Left {
                containers: 1,
                registrations: 0
            }),
            "{what:?}: right after the start: {seen:?}"
        );
        assert_eq!(gone_after(&seen), Some(0), "{what:?}: {seen:?}");
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// On a fleet machine
// ---------------------------------------------------------------------------

/// The machine's container goes, since the pass that follows the placement sees
/// that its runner is deleted. The registration made after the deletion stays.
#[tokio::test]
#[ignore = "#412: the start registers its runner after the runner is deleted, and nothing removes the registration"]
async fn a_runner_deleted_while_github_registers_it_leaves_nothing_on_a_machine() -> Result<()> {
    assert_nothing_is_left(Scene::on_a_machine(What::Runner, During::Registration).await?).await?;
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
    for during in [During::Registration, During::ContainerStart] {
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

/// The one moment a pool on machines can be deleted during a start: its
/// runner's row is recorded and no machine has room for it yet. Its request
/// goes with it, so the machine that gets room is asked for nothing.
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
