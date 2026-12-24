//! A runner is deleted while the API starts it itself (#412), on the built-in
//! host, through the operator's own requests. The deletion runs inside the call
//! the start is waiting for: one stand-in plays the runner manager and GitHub,
//! has the runner or its pool deleted when that call comes, and then answers it.
//!
//! Without a reconciler nothing removes the GitHub registration here. The tests
//! look at the removal the API leaves for it.

use std::sync::{
    Arc, Mutex, MutexGuard, OnceLock, PoisonError,
    atomic::{AtomicBool, Ordering},
};

use axum::{
    Json, Router,
    body::Bytes,
    http::{Method, StatusCode as Status, Uri},
    response::{IntoResponse as _, Response},
};
use tokio::sync::Notify;

use super::{
    placement::eventually,
    tart_outage::{app_private_key, send},
    *,
};

/// The call of the API during which the deletion runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum During {
    /// GitHub is asked for the runner's registration, or for the token with
    /// which a persistent runner registers itself.
    Registration,
    /// The manager is asked to make the runner's container.
    Container,
    /// The manager is asked to pause the running container.
    Pause,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum What {
    Runner,
    Pool,
}

/// What a request to the API needs.
struct Operator {
    client: Client,
    origin: String,
    cookie: String,
    database: SqlitePool,
}

struct World {
    what: What,
    during: During,
    operator: OnceLock<Operator>,
    /// The runner deleted and the API's answer, once that is done.
    deleted: Mutex<Option<(String, reqwest::StatusCode)>>,
    /// The containers the manager runs, by the id of their runner.
    containers: Mutex<Vec<String>>,
    /// Every call, as `METHOD /path`.
    calls: Mutex<Vec<String>>,
    /// The call the deletion ran in is not answered before [`World::go_on`].
    holds: bool,
    held: Notify,
    go_on: Notify,
    /// GitHub registers the runner, and its answer does not arrive.
    loses_the_answer: AtomicBool,
}

fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(PoisonError::into_inner)
}

impl World {
    async fn reached(&self, during: During) -> Result<()> {
        if during != self.during || lock(&self.deleted).is_some() {
            return Ok(());
        }
        let operator = self.operator.get().context("the API runs")?;
        let runner: String =
            sqlx::query_scalar("SELECT id FROM runners WHERE pool_id='ci' AND deleted_at IS NULL")
                .fetch_one(&operator.database)
                .await?;
        let request = match self.what {
            What::Pool => operator
                .client
                .delete(format!("{}/api/v1/runner-pools/ci", operator.origin)),
            What::Runner => operator
                .client
                .post(format!(
                    "{}/api/v1/runners/{runner}/action",
                    operator.origin
                ))
                .json(&json!({ "action": "delete" })),
        };
        let answer = request
            .header(header::COOKIE, &operator.cookie)
            .header(header::ORIGIN, &operator.origin)
            .send()
            .await?;
        *lock(&self.deleted) = Some((runner, answer.status()));
        if self.holds {
            self.held.notify_one();
            self.go_on.notified().await;
        }
        Ok(())
    }

    /// The stand-in manager and GitHub.
    async fn answer(&self, method: Method, uri: Uri, body: Bytes) -> Result<Response> {
        let call = format!("{method} {}", uri.path());
        lock(&self.calls).push(call.clone());
        let body: Value = serde_json::from_slice(&body).unwrap_or_default();
        let answer = match call.as_str() {
            "POST /app/installations/1/access_tokens" => {
                json!({ "token": "fake-token", "expires_at": "2099-01-01T00:00:00Z" })
            }
            "POST /orgs/octo-org/actions/runners/generate-jitconfig" => {
                self.reached(During::Registration).await?;
                if self.loses_the_answer.load(Ordering::SeqCst) {
                    bail!("GitHub's answer was lost");
                }
                json!({
                    "runner": { "id": 7, "name": body["name"], "status": "offline", "busy": false },
                    "encoded_jit_config": "jit",
                })
            }
            "POST /orgs/octo-org/actions/runners/registration-token" => {
                self.reached(During::Registration).await?;
                json!({ "token": "fake-registration", "expires_at": "2099-01-01T00:00:00Z" })
            }
            "GET /orgs/octo-org/actions/runners" => json!({ "total_count": 0, "runners": [] }),
            "POST /v1/admissions" => json!({ "leaseId": "lease-1" }),
            "GET /v1/runners" => {
                let runners = lock(&self.containers)
                    .iter()
                    .map(|runner| {
                        json!({
                            "id": format!("ctr-{runner}"), "state": "running", "provider": "docker",
                            "labels": { "io.gridops.managed": "true", "io.gridops.runner-id": runner },
                        })
                    })
                    .collect::<Vec<_>>();
                json!({ "runners": runners })
            }
            "POST /v1/runners" => {
                self.reached(During::Container).await?;
                let runner = body["runnerId"].as_str().unwrap_or_default().to_owned();
                let id = format!("ctr-{runner}");
                lock(&self.containers).push(runner);
                json!({ "id": id, "name": body["name"], "state": "running" })
            }
            _ if call.ends_with("/pause") => {
                self.reached(During::Pause).await?;
                json!({})
            }
            _ => {
                if let Some(removed) = call.strip_prefix("DELETE /v1/runners/ctr-") {
                    lock(&self.containers).retain(|runner| runner != removed);
                }
                json!({ "status": "deleted" })
            }
        };
        Ok(Json(answer).into_response())
    }

    fn called(&self, call: &str) -> bool {
        lock(&self.calls).iter().any(|made| made == call)
    }
}

/// The API with the pool `ci`, which wants one Docker runner in `mode`.
async fn scene(
    mode: &str,
    what: What,
    during: During,
    holds: bool,
) -> Result<(Fixture, Arc<World>)> {
    let world = Arc::new(World {
        what,
        during,
        operator: OnceLock::new(),
        deleted: Mutex::default(),
        containers: Mutex::default(),
        calls: Mutex::default(),
        holds,
        held: Notify::new(),
        go_on: Notify::new(),
        loses_the_answer: AtomicBool::default(),
    });
    let stand_in = Arc::clone(&world);
    let app = Router::new().fallback(move |method: Method, uri: Uri, body: Bytes| {
        let stand_in = Arc::clone(&stand_in);
        async move {
            stand_in
                .answer(method, uri, body)
                .await
                .unwrap_or_else(|error| (Status::BAD_GATEWAY, format!("{error:#}")).into_response())
        }
    });
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
    let url = format!("http://{}", listener.local_addr()?);
    tokio::spawn(async move { axum::serve(listener, app).await });
    let f = Fixture::start(
        Some(url.clone()),
        vec![
            ("GRIDOPS_GITHUB_API_URL".into(), url),
            ("GITHUB_APP_ID".into(), "1".into()),
            ("GITHUB_APP_PRIVATE_KEY".into(), app_private_key()?),
        ],
        None,
    )
    .await?;
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        r#"INSERT INTO installations (id,account_id,account_login,account_type,target_type,repository_selection,created_at,updated_at)
             VALUES (1,1,'octo-org','Organization','Organization','all',1,1);
           INSERT INTO user_installations (user_id,installation_id,permission,created_at) VALUES ('fleet-user',1,'admin',1);
           INSERT OR REPLACE INTO settings (key,value,updated_at) VALUES ('{setting}','true',1);
           INSERT INTO runner_pools (id,installation_id,name,scope,provider,providers,labels,image,docker_image,tart_image,desired_count,max_count,mode,ephemeral,created_at,updated_at)
             VALUES ('ci',1,'ci','organization','docker','["docker"]','["ci"]','runner:latest','runner:latest','',1,5,'{mode}',{ephemeral},1,1);"#,
        setting = gridops_core::builtin_host::SETTING_KEY,
        ephemeral = i64::from(mode == "ephemeral"),
    )))
    .execute(&f.database)
    .await?;
    let operator = Operator {
        client: f.client.clone(),
        origin: f.origin.clone(),
        cookie: f.cookie.clone(),
        database: f.database.clone(),
    };
    anyhow::ensure!(world.operator.set(operator).is_ok());
    Ok((f, world))
}

async fn reconcile(f: &Fixture) -> Result<(reqwest::StatusCode, String)> {
    send(
        f,
        reqwest::Method::POST,
        "/api/v1/runner-pools/ci/action",
        Some(json!({ "action": "reconcile" })),
    )
    .await
}

/// The removals left for the reconciler: the runner, its name and GitHub's id.
async fn removals(f: &Fixture) -> Result<Vec<(String, String, Option<i64>)>> {
    Ok(
        sqlx::query_as("SELECT id,runner_name,github_runner_id FROM github_runner_cleanup")
            .fetch_all(&f.database)
            .await?,
    )
}

/// The rows of the pool's runners: the status, and whether it has a container.
async fn rows(f: &Fixture) -> Result<Vec<(String, bool)>> {
    Ok(
        sqlx::query_as("SELECT status,container_id IS NOT NULL FROM runners")
            .fetch_all(&f.database)
            .await?,
    )
}

/// Whatever is deleted, and at whichever moment of the start: no container is
/// left and none is made after the deletion was seen, the capacity is given
/// back, the registration is on its way out, and the row is not back in service.
#[tokio::test]
async fn a_runner_deleted_while_the_api_starts_it_leaves_nothing() -> Result<()> {
    for mode in ["ephemeral", "persistent"] {
        for during in [During::Registration, During::Container] {
            for what in [What::Runner, What::Pool] {
                let case = format!("{mode}, {what:?} deleted during {during:?}");
                let (f, world) = scene(mode, what, during, false).await?;
                let (status, answer) = reconcile(&f).await?;
                let (runner, deletion) = lock(&world.deleted)
                    .clone()
                    .with_context(|| format!("{case}: not deleted: {answer}"))?;
                assert_eq!(deletion, StatusCode::OK, "{case}");
                assert_eq!(status, StatusCode::CONFLICT, "{case}: {answer}");
                assert_eq!(*lock(&world.containers), Vec::<String>::new(), "{case}");
                assert_eq!(
                    world.called("POST /v1/runners"),
                    during == During::Container,
                    "{case}: a container was made after the deletion"
                );
                assert!(world.called("DELETE /v1/admissions/lease-1"), "{case}");
                let removals = removals(&f).await?;
                let known = (mode == "ephemeral").then_some(7);
                assert!(
                    matches!(removals.as_slice(), [(id, name, github)]
                        if *id == runner && name.starts_with("ci-") && *github == known),
                    "{case}: {removals:?}"
                );
                let left = match what {
                    What::Runner => vec![("deleted".to_owned(), false)],
                    What::Pool => Vec::new(),
                };
                assert_eq!(rows(&f).await?, left, "{case}");
            }
        }
    }
    Ok(())
}

/// The database can't be written to when the start wants the reconciler to remove
/// its registration. Nothing else knows of that, so the API removes it itself.
#[tokio::test]
async fn a_registration_whose_removal_cannot_be_noted_is_removed_at_once() -> Result<()> {
    let (f, world) = scene("ephemeral", What::Runner, During::Registration, false).await?;
    sqlx::raw_sql(
        "CREATE TRIGGER busy BEFORE INSERT ON github_runner_cleanup
           BEGIN SELECT RAISE(ABORT,'database is locked'); END;",
    )
    .execute(&f.database)
    .await?;
    let (_, answer) = reconcile(&f).await?;
    assert_eq!(rows(&f).await?, [("deleted".to_owned(), false)], "{answer}");
    assert!(
        world.called("DELETE /orgs/octo-org/actions/runners/7"),
        "{:?}",
        lock(&world.calls)
    );
    Ok(())
}

/// GitHub's answer is lost, and the start can't write that it failed. It still
/// sees that its runner was deleted meanwhile, and has the registration that
/// GitHub may have made looked for by name.
#[tokio::test]
async fn a_failed_start_that_cannot_say_so_still_undoes_itself() -> Result<()> {
    let (f, world) = scene("ephemeral", What::Runner, During::Registration, false).await?;
    world.loses_the_answer.store(true, Ordering::SeqCst);
    // Only what writes a failure's reason fails, as if the lock came just then.
    sqlx::raw_sql("ALTER TABLE runners RENAME COLUMN failure_reason TO hidden")
        .execute(&f.database)
        .await?;
    let (_, answer) = reconcile(&f).await?;
    let (runner, _) = lock(&world.deleted).clone().context("deleted")?;
    let removals = removals(&f).await?;
    assert!(
        matches!(removals.as_slice(), [(id, _, None)] if *id == runner),
        "{removals:?}: {answer}"
    );
    Ok(())
}

/// The API ends a request after 30 seconds, and a client may go away sooner.
/// The start goes on to its end all the same, so what it made for a runner
/// deleted meanwhile is removed.
#[tokio::test]
async fn a_start_whose_request_was_cut_off_still_undoes_itself() -> Result<()> {
    let (f, world) = scene("persistent", What::Runner, During::Container, true).await?;
    let request = tokio::spawn(
        f.client
            .post(format!("{}/api/v1/runner-pools/ci/action", f.origin))
            .header(header::COOKIE, &f.cookie)
            .header(header::ORIGIN, &f.origin)
            .json(&json!({ "action": "reconcile" }))
            .send(),
    );
    tokio::time::timeout(Duration::from_secs(30), world.held.notified()).await?;
    request.abort();
    // The API drops what the request ran once it sees the connection closed.
    tokio::time::sleep(Duration::from_secs(1)).await;
    world.go_on.notify_one();
    eventually("the undone start", || async {
        Ok(
            (world.called("DELETE /v1/admissions/lease-1") && !removals(&f).await?.is_empty())
                .then_some(()),
        )
    })
    .await?;
    assert_eq!(*lock(&world.containers), Vec::<String>::new());
    assert_eq!(rows(&f).await?, [("deleted".to_owned(), false)]);
    Ok(())
}

/// An action on a running container that is deleted meanwhile does not put its
/// row back in service, and neither does a look at the pool's containers.
#[tokio::test]
async fn a_deleted_runner_gets_no_other_status() -> Result<()> {
    let (f, world) = scene("ephemeral", What::Runner, During::Pause, false).await?;
    let (status, answer) = reconcile(&f).await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(rows(&f).await?, [("online".to_owned(), true)]);
    let runner: String = sqlx::query_scalar("SELECT id FROM runners")
        .fetch_one(&f.database)
        .await?;
    send(
        &f,
        reqwest::Method::POST,
        &format!("/api/v1/runners/{runner}/action"),
        Some(json!({ "action": "pause" })),
    )
    .await?;
    assert!(lock(&world.deleted).is_some(), "deleted during the pause");
    assert_eq!(rows(&f).await?, [("deleted".to_owned(), true)], "paused");

    // Two more, the older one deleted while the API writes what it saw of the
    // newer one.
    sqlx::raw_sql(
        "UPDATE runner_pools SET desired_count=0;
         INSERT INTO runners (id,pool_id,name,provider,status,container_id,created_at,updated_at)
           VALUES ('older','ci','older','docker','online','ctr-older',1,1),
                  ('newer','ci','newer','docker','online','ctr-newer',2,2);
         CREATE TRIGGER meanwhile AFTER UPDATE OF last_heartbeat_at ON runners WHEN NEW.id='newer'
           BEGIN UPDATE runners SET status='deleted',deleted_at=1 WHERE id='older'; END;",
    )
    .execute(&f.database)
    .await?;
    let (status, answer) = reconcile(&f).await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let status: String = sqlx::query_scalar("SELECT status FROM runners WHERE id='older'")
        .fetch_one(&f.database)
        .await?;
    assert_eq!(status, "deleted", "reconciled");
    Ok(())
}
