//! Pausing, scaling or reconciling a pool through the API removes an idle runner
//! only once GitHub removed its registration (#452): when GitHub answers with an
//! error, or that the runner is running a job, it stays, and the reconciler tries
//! again. Deleting a runner is an order and waits for no answer.

use std::sync::{
    Arc, Mutex, PoisonError,
    atomic::{AtomicU16, Ordering},
};

use axum::{Json, Router, http::Method, response::IntoResponse as _, routing::post};

use super::{
    tart_outage::{app_private_key, send},
    *,
};

type Calls = Arc<Mutex<Vec<String>>>;

async fn serve(app: Router) -> Result<String> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", listener.local_addr()?);
    tokio::spawn(async move { axum::serve(listener, app).await });
    Ok(url)
}

/// What [`github`] answers a removal with when it gives no answer, and when it gives
/// the server no token to ask with.
const HANGS: u16 = 0;
const NO_TOKEN: u16 = 1;

/// It says that it was asked, with [`ASKED`], and answers the status that is set then.
const WAITS: u16 = 2;
const ASKED: u16 = 3;

/// The value of `answer` once it is `wanted`.
async fn until(answer: &AtomicU16, wanted: impl Fn(u16) -> bool) -> u16 {
    loop {
        let status = answer.load(Ordering::SeqCst);
        if wanted(status) {
            return status;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
}

/// GitHub, which answers the status `answer` and `message` when asked to remove a runner.
async fn github(answer: Arc<AtomicU16>, message: &'static str) -> Result<String> {
    let tokens = Arc::clone(&answer);
    serve(
        Router::new()
            .route(
                "/app/installations/{id}/access_tokens",
                post(move || async move {
                    if tokens.load(Ordering::SeqCst) == NO_TOKEN {
                        return axum::http::StatusCode::INTERNAL_SERVER_ERROR.into_response();
                    }
                    Json(json!({ "token": "stand-in", "expires_at": "2099-01-01T00:00:00Z" }))
                        .into_response()
                }),
            )
            .fallback(move |method: Method| {
                let answer = Arc::clone(&answer);
                let status = if method == Method::DELETE {
                    answer.load(Ordering::SeqCst)
                } else {
                    500
                };
                async move {
                    if status == HANGS {
                        tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
                    }
                    let status = if status == WAITS {
                        answer.store(ASKED, Ordering::SeqCst);
                        until(&answer, |status| status != ASKED).await
                    } else {
                        status
                    };
                    (
                        axum::http::StatusCode::from_u16(status)
                            .unwrap_or(axum::http::StatusCode::INTERNAL_SERVER_ERROR),
                        Json(json!({ "message": message })),
                    )
                }
            }),
    )
    .await
}

/// A runner manager whose two containers run; notes the removals asked for.
async fn manager(removals: Calls) -> Result<String> {
    serve(
        Router::new().fallback(move |method: Method, uri: axum::http::Uri| {
            let removals = Arc::clone(&removals);
            async move {
                if method == Method::DELETE {
                    removals
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .push(uri.path().to_owned());
                }
                Json(json!({ "runners": [
                { "id": "ctr-one", "name": "one", "state": "running" },
                { "id": "ctr-two", "name": "two", "state": "running" },
            ] }))
            }
        }),
    )
    .await
}

struct World {
    f: Fixture,
    removals: Calls,
    /// The status GitHub answers a removal with.
    answer: Arc<AtomicU16>,
}

impl World {
    async fn new(status: u16, message: &'static str) -> Result<Self> {
        let removals = Calls::default();
        let answer = Arc::new(AtomicU16::new(status));
        let f = Fixture::start(
            Some(manager(Arc::clone(&removals)).await?),
            vec![
                (
                    "GRIDOPS_GITHUB_API_URL".into(),
                    github(Arc::clone(&answer), message).await?,
                ),
                ("GITHUB_APP_ID".into(), "1".into()),
                ("GITHUB_APP_PRIVATE_KEY".into(), app_private_key()?),
            ],
            None,
        )
        .await?;
        sqlx::raw_sql(
            r#"INSERT INTO installations (id,account_id,account_login,account_type,target_type,repository_selection,created_at,updated_at)
                 VALUES (1,1,'octo-org','Organization','Organization','all',1,1);
               INSERT INTO user_installations (user_id,installation_id,permission,created_at) VALUES ('fleet-user',1,'admin',1);
               INSERT OR REPLACE INTO settings (key,value,updated_at) VALUES ('builtinRunnerHostEnabled','true',1);
               INSERT INTO runner_pools (id,installation_id,name,scope,provider,providers,labels,image,docker_image,tart_image,desired_count,max_count,configuration_version,created_at,updated_at)
                 VALUES ('ci',1,'ci','organization','docker','["docker"]','["ci"]','runner:latest','runner:latest','',2,5,1,1,1);
               INSERT INTO runners (id,pool_id,name,provider,status,container_id,github_runner_id,configuration_version,created_at,updated_at)
                 VALUES ('one','ci','one','docker','online','ctr-one',1,1,1,1),
                        ('two','ci','two','docker','online','ctr-two',2,1,2,2);"#,
        )
        .execute(&f.database)
        .await?;
        Ok(Self {
            f,
            removals,
            answer,
        })
    }

    async fn act(&self, path: &str, action: Value) -> Result<()> {
        let (status, answer) = send(&self.f, reqwest::Method::POST, path, Some(action)).await?;
        anyhow::ensure!(status == StatusCode::OK, "{status}: {answer}");
        Ok(())
    }

    async fn left(&self) -> Result<Vec<(String, bool)>> {
        Ok(
            sqlx::query_as("SELECT id,busy FROM runners WHERE deleted_at IS NULL ORDER BY id")
                .fetch_all(&self.f.database)
                .await?,
        )
    }

    fn containers_removed(&self) -> usize {
        self.removals
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }
}

const POOL: &str = "/api/v1/runner-pools/ci/action";

/// What an operator does with the pool, and what has changed before.
fn actions() -> [(&'static str, &'static str, Value); 4] {
    [
        ("pause", "", json!({ "action": "pause" })),
        ("scale", "", json!({ "action": "scale", "desiredCount": 0 })),
        (
            "reconcile a changed pool",
            "UPDATE runner_pools SET configuration_version=2",
            json!({ "action": "reconcile" }),
        ),
        (
            "reconcile a paused pool",
            "UPDATE runner_pools SET paused=1",
            json!({ "action": "reconcile" }),
        ),
    ]
}

#[tokio::test]
async fn an_idle_runner_stays_when_github_answers_with_an_error() -> Result<()> {
    for (what, before, action) in actions() {
        let world = World::new(500, "It broke").await?;
        sqlx::raw_sql(before).execute(&world.f.database).await?;
        for status in [500, 403, 429, 404] {
            world.answer.store(status, Ordering::SeqCst);
            world.act(POOL, action.clone()).await?;
            assert_eq!(world.left().await?.len(), 2, "{what}, {status}");
            assert_eq!(world.containers_removed(), 0, "{what}, {status}");
            let retried: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM github_runner_cleanup")
                .fetch_one(&world.f.database)
                .await?;
            assert_eq!(
                retried, 0,
                "{what}, {status}: the registration of a runner in service is to be removed"
            );
        }
    }
    Ok(())
}

/// Nor does it go when GitHub gives no answer, or no token. The operator doesn't wait
/// for GitHub longer than a few seconds.
#[tokio::test]
async fn an_idle_runner_stays_when_github_gives_no_answer_or_no_token() -> Result<()> {
    for answer in [HANGS, NO_TOKEN] {
        let world = World::new(answer, "It broke").await?;
        let began = std::time::Instant::now();
        world.act(POOL, json!({ "action": "pause" })).await?;
        assert!(began.elapsed().as_secs() < 20, "{answer}");
        assert_eq!(world.left().await?.len(), 2, "{answer}");
        assert_eq!(world.containers_removed(), 0, "{answer}");
    }
    Ok(())
}

/// The reconciler leaves the runners of a paused Bitbucket pool to this request, so
/// GitHub's silence about one runner must not keep those of another platform,
/// whichever comes first. (With GitLab's here, whose removal needs no answer.)
#[tokio::test]
async fn a_runner_of_another_platform_goes_though_github_fails_about_one() -> Result<()> {
    for (other, githubs) in [("one", "two"), ("two", "one")] {
        let world = World::new(500, "It broke").await?;
        sqlx::query("UPDATE runners SET ci_platform='gitlab',github_runner_id=NULL WHERE id=?")
            .bind(other)
            .execute(&world.f.database)
            .await?;
        world.act(POOL, json!({ "action": "pause" })).await?;
        assert_eq!(world.left().await?, [(githubs.to_owned(), false)]);
    }
    Ok(())
}

/// Nor does it keep one that never had a container: that has no job.
#[tokio::test]
async fn a_runner_without_a_container_goes_though_github_fails_about_one() -> Result<()> {
    for (without, with) in [("one", "two"), ("two", "one")] {
        let world = World::new(500, "It broke").await?;
        sqlx::query("UPDATE runners SET container_id=NULL WHERE id=?")
            .bind(without)
            .execute(&world.f.database)
            .await?;
        world.act(POOL, json!({ "action": "pause" })).await?;
        assert_eq!(world.left().await?, [(with.to_owned(), false)]);
    }
    Ok(())
}

#[tokio::test]
async fn a_runner_github_says_has_a_job_stays_and_is_busy() -> Result<()> {
    for (what, before, action) in actions() {
        let world = World::new(
            422,
            "Runner \"one\" is currently running a job and cannot be deleted.",
        )
        .await?;
        sqlx::raw_sql(before).execute(&world.f.database).await?;
        world.act(POOL, action).await?;
        let left = world.left().await?;
        assert_eq!(left.len(), 2, "{what}");
        assert!(left.iter().any(|(_, busy)| *busy), "{what}: {left:?}");
        assert_eq!(world.containers_removed(), 0, "{what}");
    }
    Ok(())
}

/// What was so before stays so: GitHub removes the registration, and the runner
/// goes; and a runner somebody deletes goes whatever GitHub says.
#[tokio::test]
async fn a_removed_registration_and_an_order_end_a_runner() -> Result<()> {
    let world = World::new(204, "").await?;
    world.act(POOL, json!({ "action": "pause" })).await?;
    assert_eq!(world.left().await?, []);
    assert_eq!(world.containers_removed(), 2);

    for status in [500, 429] {
        let world = World::new(status, "It broke").await?;
        world
            .act("/api/v1/runners/one/action", json!({ "action": "delete" }))
            .await?;
        assert_eq!(world.left().await?, [("two".to_owned(), false)]);
        assert_eq!(world.containers_removed(), 1);
    }
    Ok(())
}

/// While GitHub removes the registration of a deleted runner, another process notes
/// that somebody has to look for one again: that note outlives GitHub's answer. An
/// older one is done with it (#480).
#[tokio::test]
async fn a_note_written_while_github_answers_a_deletion_is_not_forgotten() -> Result<()> {
    const NOTE: &str = "INSERT INTO github_runner_cleanup (id,installation_id,target_owner,runner_name,next_attempt_at,created_at,updated_at)
        VALUES ('one',1,'octo-org','one',?1,?1,?1) ON CONFLICT(id) DO UPDATE SET updated_at=excluded.updated_at";
    for (before, during, left) in [
        (Some(1_i64), None, None),
        (None, Some(2_i64), Some(2_i64)),
        (Some(1), Some(2), Some(2)),
    ] {
        let case = format!("noted before: {before:?}, during: {during:?}");
        let world = World::new(WAITS, "").await?;
        if let Some(at) = before {
            sqlx::query(NOTE)
                .bind(at)
                .execute(&world.f.database)
                .await?;
        }
        let meanwhile = async {
            tokio::time::timeout(
                std::time::Duration::from_secs(4),
                until(&world.answer, |status| status == ASKED),
            )
            .await?;
            if let Some(at) = during {
                sqlx::query(NOTE)
                    .bind(at)
                    .execute(&world.f.database)
                    .await?;
            }
            world.answer.store(204, Ordering::SeqCst);
            anyhow::Ok(())
        };
        let (deleted, renewed) = tokio::join!(
            world.act("/api/v1/runners/one/action", json!({ "action": "delete" })),
            meanwhile
        );
        renewed?;
        deleted?;
        let note: Option<i64> =
            sqlx::query_scalar("SELECT updated_at FROM github_runner_cleanup WHERE id='one'")
                .fetch_optional(&world.f.database)
                .await?;
        assert_eq!(note, left, "{case}");
        assert_eq!(world.left().await?, [("two".to_owned(), false)], "{case}");
    }
    Ok(())
}
