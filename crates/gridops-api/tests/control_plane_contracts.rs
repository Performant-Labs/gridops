use std::{
    env,
    path::{Path as FsPath, PathBuf},
    process::{Child, Command, Stdio},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, anyhow};
use axum::{
    Json, Router,
    extract::{Path, State},
    routing::{get, post},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use gridops_core::{
    compatible_runner_provider, connect_database_path,
    crypto::{Vault, hash_token},
    models::CreateRunnerPool,
    runner_system_labels, scale_up_target,
};
use hmac::{Hmac, Mac as _};
use reqwest::{Client, StatusCode, header};
use rsa::pkcs1::{EncodeRsaPrivateKey as _, LineEnding};
use serde_json::{Value, json};
use sha2::Sha256;
use sqlx::{Row as _, SqlitePool};
use tokio::{sync::Mutex, time::sleep};
use uuid::Uuid;

type HmacSha256 = Hmac<Sha256>;

#[path = "support/api_process.rs"]
mod api_process;
#[path = "support/openapi_schema.rs"]
mod openapi_schema;

const SESSION_SECRET: &str = "integration-session-secret";
const WEBHOOK_SECRET: &str = "integration-webhook-secret";
const ENCRYPTION_KEY: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";

struct ApiFixture {
    child: Child,
    client: Client,
    base_url: String,
    database_path: PathBuf,
    /// The token of the session this fixture seeds in its own database.
    session_token: String,
    /// Holds the database. Last, and `Drop` stops the API first, so the
    /// folder is removed only once nothing writes to it.
    _directory: tempfile::TempDir,
}

impl ApiFixture {
    async fn start() -> Result<Self> {
        Self::start_with(&[]).await
    }

    async fn start_with(extra_env: &[(&str, String)]) -> Result<Self> {
        Self::start_on(None, 0, extra_env).await
    }

    /// Starts the API on `port` if it can have it, as if choosing a free
    /// port had picked `port`: the case where another process takes the
    /// chosen port before the API binds it (#124).
    async fn start_trying_port_first(port: u16) -> Result<Self> {
        Self::start_on(Some(port), 0, &[]).await
    }

    /// Starts the API as a loaded machine does, idle for `seconds` after it
    /// is spawned and before it binds: longer than a fixture used to wait.
    async fn start_slow_to_bind(seconds: u64) -> Result<Self> {
        Self::start_on(None, seconds, &[]).await
    }

    async fn start_on(
        first_port: Option<u16>,
        idle_seconds: u64,
        extra_env: &[(&str, String)],
    ) -> Result<Self> {
        let database_path_temp = tempfile::Builder::new()
            .prefix("gridops-api-test-")
            .tempdir()?;
        let database_path = database_path_temp.path().join("db.sqlite");
        // Unique to this fixture, so no other API knows it (#124). The
        // cookie splits on the first `.`, which a simple UUID never holds.
        let session_token = format!("fixture-session-{}", Uuid::new_v4().simple());
        let client = Client::builder().build()?;
        // Seeded once, before the API starts: every attempt below runs on
        // this database, and its identity check needs the session.
        let started = async {
            Self::seed_identity(&database_path, &session_token, "member").await?;
            let cookie = session_cookie_for(&session_token)?;
            let binary = env!("CARGO_BIN_EXE_gridops-api");
            api_process::start(
                &client,
                first_port
                    .into_iter()
                    .map(Some)
                    .chain(std::iter::repeat(None)),
                &cookie,
                |base_url| {
                    let mut command = if idle_seconds == 0 {
                        Command::new(binary)
                    } else {
                        // The same process becomes the API once the shell
                        // execs it, so the fixture sees one live child.
                        let mut shell = Command::new("/bin/sh");
                        shell
                            .arg("-c")
                            .arg(format!("sleep {idle_seconds}; exec \"$0\""))
                            .arg(binary);
                        shell
                    };
                    command
                        .env("GRIDOPS_BASE_URL", base_url)
                        .env("GRIDOPS_FLEET_ALLOW_LOOPBACK_HTTP", "true")
                        .env("GRIDOPS_API_BIND", base_url.trim_start_matches("http://"))
                        .env("GRIDOPS_DATABASE_PATH", &database_path)
                        .env("GRIDOPS_SESSION_SECRET", SESSION_SECRET)
                        .env("GRIDOPS_ENCRYPTION_KEY", ENCRYPTION_KEY)
                        .env("GITHUB_CLIENT_ID", "integration-client")
                        .env("GITHUB_CLIENT_SECRET", "integration-secret")
                        .env("GITHUB_WEBHOOK_SECRET", WEBHOOK_SECRET)
                        .env("GRIDOPS_WEBHOOK_ACTIVE", "false")
                        .env("GRIDOPS_MANAGER_URL", "http://127.0.0.1:9")
                        .envs(extra_env.iter().map(|(name, value)| (*name, value)))
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .spawn()
                        .context("failed to start the API fixture")
                },
            )
            .await
        }
        .await;
        let (child, base_url) = started?;
        Ok(Self {
            child,
            client,
            base_url,
            database_path,
            session_token,
            _directory: database_path_temp,
        })
    }

    async fn database(&self) -> Result<SqlitePool> {
        connect_database_path(&self.database_path).await
    }

    async fn seed_identity(database_path: &FsPath, session_token: &str, role: &str) -> Result<()> {
        let database = connect_database_path(database_path).await?;
        let now = gridops_core::now_millis();
        sqlx::query("INSERT INTO users (id,github_id,login,role,access_token,last_login_at,created_at,updated_at) VALUES ('user-1',1,'fixture',?,?, ?,?,?)")
            .bind(role)
            .bind("")
            .bind(now)
            .bind(now)
            .bind(now)
            .execute(&database)
            .await?;
        sqlx::query("INSERT INTO installations (id,account_id,account_login,account_type,target_type,repository_selection,created_at,updated_at) VALUES (42,42,'fixture','Organization','Organization','selected',?,?)")
            .bind(now)
            .bind(now)
            .execute(&database)
            .await?;
        sqlx::query("INSERT INTO user_installations (user_id,installation_id,permission,created_at) VALUES ('user-1',42,'admin',?)")
            .bind(now)
            .execute(&database)
            .await?;
        sqlx::query("INSERT INTO sessions (id,token_hash,user_id,expires_at,last_seen_at,created_at) VALUES ('session-1',?,?, ?,?,?)")
            .bind(hash_token(session_token))
            .bind("user-1")
            .bind(now + 3_600_000)
            .bind(now)
            .bind(now)
            .execute(&database)
            .await?;
        database.close().await;
        Ok(())
    }

    /// The cookie of the session this fixture seeded in its own database.
    fn session_cookie(&self) -> Result<String> {
        session_cookie_for(&self.session_token)
    }

    fn webhook_signature(body: &str) -> Result<String> {
        let mut mac = HmacSha256::new_from_slice(WEBHOOK_SECRET.as_bytes())?;
        mac.update(body.as_bytes());
        Ok(format!(
            "sha256={}",
            hex::encode(mac.finalize().into_bytes())
        ))
    }

    async fn post_webhook(
        &self,
        delivery: &str,
        body: &str,
        signature: &str,
    ) -> Result<reqwest::Response> {
        self.post_webhook_event(delivery, "ping", body, signature)
            .await
    }

    /// The status webhook delivery `id` settles in. Since #342 the API
    /// answers a delivery first and processes it in the background, so this
    /// waits up to ten seconds for it to leave `received`.
    async fn settled_delivery(database: &SqlitePool, id: &str) -> Result<String> {
        let status = || {
            sqlx::query_scalar::<_, String>("SELECT status FROM webhook_deliveries WHERE id=?")
                .bind(id)
                .fetch_one(database)
        };
        for _ in 0..200 {
            let current = status().await?;
            if current != "received" {
                return Ok(current);
            }
            sleep(Duration::from_millis(50)).await;
        }
        Ok(status().await?)
    }

    async fn post_webhook_event(
        &self,
        delivery: &str,
        event: &str,
        body: &str,
        signature: &str,
    ) -> Result<reqwest::Response> {
        Ok(self
            .client
            .post(format!("{}/api/v1/webhooks/github", self.base_url))
            .header("x-github-delivery", delivery)
            .header("x-github-event", event)
            .header("x-hub-signature-256", signature)
            .body(body.to_owned())
            .send()
            .await?)
    }
}

/// The signed cookie that carries `token`.
fn session_cookie_for(token: &str) -> Result<String> {
    let mut mac = HmacSha256::new_from_slice(SESSION_SECRET.as_bytes())?;
    mac.update(token.as_bytes());
    Ok(format!(
        "gridops_session={token}.{}",
        URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes())
    ))
}

impl Drop for ApiFixture {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[tokio::test]
async fn api_routes_enforce_authentication_and_admin_boundaries() -> Result<()> {
    let fixture = ApiFixture::start().await?;

    let unauthenticated = fixture
        .client
        .get(format!("{}/api/v1/backups/database", fixture.base_url))
        .send()
        .await?;
    assert_eq!(unauthenticated.status(), StatusCode::UNAUTHORIZED);

    let member_settings = fixture
        .client
        .get(format!("{}/api/v1/backups/database", fixture.base_url))
        .header(header::COOKIE, fixture.session_cookie()?)
        .send()
        .await?;
    assert_eq!(member_settings.status(), StatusCode::FORBIDDEN);
    Ok(())
}

/// The fixture used to choose a port by binding it and letting it go, so
/// another process could take the port before the API bound it. That
/// process then answered the health check and every request (#124: a
/// member got 401 instead of 403). The fixture must notice and move.
#[tokio::test]
async fn the_fixture_moves_off_a_port_another_server_answers_on() -> Result<()> {
    // Healthy to anyone, and it knows no session.
    let foreign = Router::new()
        .route(
            "/api/health",
            get(|| async { Json(json!({ "status": "ok" })) }),
        )
        .fallback(|| async { axum::http::StatusCode::UNAUTHORIZED });
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
    let taken = listener.local_addr()?.port();
    let server = tokio::spawn(async move { axum::serve(listener, foreign).await });

    let fixture = ApiFixture::start_trying_port_first(taken).await?;
    server.abort();
    assert_ne!(
        fixture.base_url,
        format!("http://127.0.0.1:{taken}"),
        "the fixture kept the port another server answers on"
    );
    let me = fixture
        .client
        .get(format!("{}/api/v1/auth/me", fixture.base_url))
        .header(header::COOKIE, fixture.session_cookie()?)
        .send()
        .await?;
    assert_eq!(
        me.status(),
        StatusCode::OK,
        "the fixture's own API knows its session"
    );
    Ok(())
}

/// On a loaded CI runner the API can take seconds to bind (2026-11-22: three
/// fixtures in a row gave up at 3 s). A fixture whose API is still running
/// waits for it; giving up only moves it to another port that is as slow.
#[tokio::test]
async fn a_fixture_waits_for_its_own_api_however_slow_it_is_to_bind() -> Result<()> {
    let fixture = ApiFixture::start_slow_to_bind(4).await?;
    let me = fixture
        .client
        .get(format!("{}/api/v1/auth/me", fixture.base_url))
        .header(header::COOKIE, fixture.session_cookie()?)
        .send()
        .await?;
    assert_eq!(me.status(), StatusCode::OK);
    Ok(())
}

/// Another fixture's API is the likeliest process to take a fixture's port,
/// and it seeds a session too. Were the sessions the same, it would accept
/// this fixture's cookie and the fixture could not tell it from its own.
#[tokio::test]
async fn a_fixtures_session_is_unknown_to_another_fixtures_api() -> Result<()> {
    let (first, second) = tokio::try_join!(ApiFixture::start(), ApiFixture::start())?;
    let me = |fixture: &ApiFixture, cookie: String| {
        fixture
            .client
            .get(format!("{}/api/v1/auth/me", fixture.base_url))
            .header(header::COOKIE, cookie)
            .send()
    };
    assert_eq!(
        me(&second, second.session_cookie()?).await?.status(),
        StatusCode::OK
    );
    assert_eq!(
        me(&second, first.session_cookie()?).await?.status(),
        StatusCode::UNAUTHORIZED,
        "another fixture's API accepted this fixture's session"
    );
    Ok(())
}

#[tokio::test]
async fn health_is_public_and_names_the_version_and_the_build() -> Result<()> {
    let fixture = ApiFixture::start().await?;
    let health: Value = fixture
        .client
        .get(format!("{}/api/health", fixture.base_url))
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(health["status"], "ok");
    assert_eq!(health["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(
        health["buildNumber"],
        json!(gridops_core::build_info::build_number()),
        "{health}"
    );
    assert_eq!(
        health["commit"],
        json!(gridops_core::build_info::commit()),
        "{health}"
    );
    Ok(())
}

#[tokio::test]
async fn installer_is_public_and_points_at_this_deployment() -> Result<()> {
    let fixture = ApiFixture::start().await?;

    for path in ["install.sh"] {
        let response = fixture
            .client
            .get(format!("{}/{path}", fixture.base_url))
            .send()
            .await?;
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        let script = response.text().await?;
        assert!(
            !script.contains("__GRIDOPS_"),
            "{path} has a placeholder left"
        );
        let quoted = |value: &str| [format!("\"{value}\""), format!("'{value}'")];
        assert!(
            quoted(&fixture.base_url)
                .iter()
                .any(|v| script.contains(v.as_str())),
            "{path} doesn't carry the address"
        );
        assert!(
            quoted(env!("CARGO_PKG_VERSION"))
                .iter()
                .any(|v| script.contains(v.as_str())),
            "{path} doesn't carry the version"
        );
        // Installers pin the release version, which names a release asset; the build number never goes into it.
        assert!(!script.contains("+build"), "{path} carries a build number");
    }
    // Windows is not a deployment target.
    let windows = fixture
        .client
        .get(format!("{}/install.ps1", fixture.base_url))
        .send()
        .await?;
    assert_eq!(windows.status(), StatusCode::NOT_FOUND);
    Ok(())
}

#[tokio::test]
async fn a_queued_run_with_a_running_job_shows_as_in_progress_with_its_waiting_jobs() -> Result<()>
{
    let fixture = ApiFixture::start().await?;
    let database = fixture.database().await?;
    // GitHub still lists run 100 as queued: one job runs while two wait for a
    // runner. Run 101 finished but left a job listed as queued.
    sqlx::raw_sql(
        r#"
        INSERT INTO repositories (id,installation_id,owner,name,full_name,private,default_branch,html_url,last_synced_at,created_at,updated_at)
          VALUES (7,42,'fixture','app','fixture/app',0,'main','https://github.com/fixture/app',1,1,1);
        INSERT INTO workflow_runs (id,repository_id,workflow_name,run_number,event,status,head_sha,html_url,github_created_at,github_updated_at,created_at,updated_at)
          VALUES
          (100,7,'CI',2,'push','queued','abc','https://github.com/fixture/app/actions/runs/100',2,2,2,2),
          (101,7,'Release',1,'push','completed','abd','https://github.com/fixture/app/actions/runs/101',1,1,1,1);
        INSERT INTO workflow_jobs (id,run_id,name,status,labels,html_url,created_at,updated_at)
          VALUES
          (1000,100,'build','in_progress','["self-hosted"]','https://github.com/fixture/app/actions/runs/100/job/1000',2,2),
          (1001,100,'test','queued','["self-hosted"]','https://github.com/fixture/app/actions/runs/100/job/1001',2,2),
          (1002,100,'lint','queued','["self-hosted"]','https://github.com/fixture/app/actions/runs/100/job/1002',2,2),
          (1010,101,'publish','queued','["self-hosted"]','https://github.com/fixture/app/actions/runs/101/job/1010',1,1);
        "#,
    )
    .execute(&database)
    .await?;

    let get = |path: &'static str| {
        let request = fixture
            .client
            .get(format!("{}{path}", fixture.base_url))
            .header(header::COOKIE, fixture.session_cookie().unwrap_or_default());
        async move {
            let response = request.send().await?;
            assert_eq!(response.status(), StatusCode::OK, "{path}");
            Ok::<Value, anyhow::Error>(response.json().await?)
        }
    };
    let shown = |run: &Value| (run["status"].clone(), run["waitingJobs"].clone());
    let running = (Value::from("in_progress"), Value::from(2));
    let finished = (Value::from("completed"), Value::from(0));

    let list = get("/api/v1/workflow-runs").await?;
    let by_id = |id: i64| {
        list["items"]
            .as_array()
            .and_then(|items| items.iter().find(|run| run["id"] == id))
            .cloned()
            .unwrap_or_default()
    };
    assert_eq!(shown(&by_id(100)), running);
    assert_eq!(shown(&by_id(101)), finished);
    assert_eq!(shown(&get("/api/v1/workflow-runs/100").await?), running);
    let overview = get("/api/v1/overview").await?;
    let recent = overview["runs"]
        .as_array()
        .and_then(|runs| runs.iter().find(|run| run["id"] == 100))
        .cloned()
        .unwrap_or_default();
    assert_eq!(shown(&recent), running);
    Ok(())
}

#[tokio::test]
async fn webhook_signature_idempotency_and_rejection_are_persistent() -> Result<()> {
    let fixture = ApiFixture::start().await?;
    let body = r#"{"zen":"fixture"}"#;
    let signature = ApiFixture::webhook_signature(body)?;

    let accepted = fixture.post_webhook("delivery-1", body, &signature).await?;
    assert_eq!(accepted.status(), StatusCode::ACCEPTED);
    assert_eq!(accepted.json::<Value>().await?["accepted"], true);

    let duplicate = fixture.post_webhook("delivery-1", body, &signature).await?;
    assert_eq!(duplicate.status(), StatusCode::ACCEPTED);
    assert_eq!(duplicate.json::<Value>().await?["duplicate"], true);

    let rejected = fixture
        .post_webhook("delivery-2", body, "sha256=invalid")
        .await?;
    assert_eq!(rejected.status(), StatusCode::UNAUTHORIZED);
    let database = fixture.database().await?;
    let status = sqlx::query_scalar::<_, String>(
        "SELECT status FROM webhook_deliveries WHERE id='delivery-2'",
    )
    .fetch_one(&database)
    .await?;
    assert_eq!(status, "rejected");
    let deliveries = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM webhook_deliveries WHERE id='delivery-1'",
    )
    .fetch_one(&database)
    .await?;
    assert_eq!(deliveries, 1);
    Ok(())
}

#[tokio::test]
async fn webhook_retry_requires_admin_and_reprocesses_verified_delivery() -> Result<()> {
    let fixture = ApiFixture::start().await?;
    let database = fixture.database().await?;
    let now = gridops_core::now_millis();
    sqlx::query("INSERT INTO webhook_deliveries (id,event,signature_valid,status,payload,received_at) VALUES ('retry-1','ping',1,'failed',?,?)")
        .bind(r#"{"zen":"retry"}"#)
        .bind(now)
        .execute(&database)
        .await?;

    let denied = fixture
        .client
        .post(format!(
            "{}/api/v1/webhooks/retry-1/retry",
            fixture.base_url
        ))
        .header(header::COOKIE, fixture.session_cookie()?)
        .header(header::ORIGIN, &fixture.base_url)
        .send()
        .await?;
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);

    sqlx::query("UPDATE users SET role='admin' WHERE id='user-1'")
        .execute(&database)
        .await?;
    let retried = fixture
        .client
        .post(format!(
            "{}/api/v1/webhooks/retry-1/retry",
            fixture.base_url
        ))
        .header(header::COOKIE, fixture.session_cookie()?)
        .header(header::ORIGIN, &fixture.base_url)
        .send()
        .await?;
    assert_eq!(retried.status(), StatusCode::OK);
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT status FROM webhook_deliveries WHERE id='retry-1'")
            .fetch_one(&database)
            .await?,
        "processed"
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM audit_events WHERE action='webhook.retried'"
        )
        .fetch_one(&database)
        .await?,
        1
    );
    Ok(())
}

/// Each run cancellation's run id and `Authorization` header.
type SeenTokens = Arc<Mutex<Vec<(i64, String)>>>;

/// Stands in for api.github.com: reports the App renamed to `gridopsbot` and
/// moved to that organization, mints installation tokens and records the
/// token each run cancellation arrives with. It refuses the user's token for
/// run 3, as GitHub does when the person can't write to the repository.
async fn fake_github() -> Result<(String, SeenTokens)> {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let app = Router::new()
        .route(
            "/app",
            get(|| async {
                Json(json!({
                    "slug": "gridopsbot",
                    "owner": { "login": "gridopsbot", "type": "Organization" },
                }))
            }),
        )
        .route(
            "/app/installations/{id}/access_tokens",
            post(|| async {
                Json(json!({
                    "token": "installation-token",
                    "expires_at": (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339(),
                }))
            }),
        )
        .route(
            "/repos/{owner}/{repo}/actions/runs/{run_id}/cancel",
            post(
                |State(seen): State<SeenTokens>,
                 Path((_, _, run_id)): Path<(String, String, i64)>,
                 headers: axum::http::HeaderMap| async move {
                    let token = headers
                        .get(header::AUTHORIZATION)
                        .and_then(|value| value.to_str().ok())
                        .unwrap_or_default()
                        .to_owned();
                    let refused = run_id == 3 && token == "Bearer user-token";
                    seen.lock().await.push((run_id, token));
                    if refused {
                        axum::http::StatusCode::FORBIDDEN
                    } else {
                        axum::http::StatusCode::ACCEPTED
                    }
                },
            ),
        )
        .with_state(Arc::clone(&seen));
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
    let url = format!("http://{}", listener.local_addr()?);
    tokio::spawn(async move { axum::serve(listener, app).await });
    Ok((url, seen))
}

fn app_private_key() -> Result<String> {
    let key = rsa::RsaPrivateKey::new(&mut rsa::rand_core::OsRng, 2048)?;
    Ok(key.to_pkcs1_pem(LineEnding::LF)?.to_string())
}

#[tokio::test]
async fn links_follow_the_github_app_to_its_new_name_and_owner() -> Result<()> {
    let (github_url, _) = fake_github().await?;
    let fixture = ApiFixture::start_with(&[
        ("GRIDOPS_GITHUB_API_URL", github_url),
        ("GITHUB_APP_ID", "1".into()),
        ("GITHUB_APP_PRIVATE_KEY", app_private_key()?),
        ("GITHUB_APP_SLUG", "gridops-self-hosted".into()),
    ])
    .await?;
    let read = |path: &str| {
        fixture
            .client
            .get(format!("{}{path}", fixture.base_url))
            .header(header::COOKIE, fixture.session_cookie().unwrap_or_default())
            .send()
    };

    // The API asks GitHub for the App's name as it starts.
    let mut install_url = Value::Null;
    for _ in 0..60 {
        install_url = read("/api/v1/runner-pools/options")
            .await?
            .json::<Value>()
            .await?["installUrl"]
            .clone();
        if install_url != "https://github.com/apps/gridops-self-hosted/installations/new" {
            break;
        }
        sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(
        install_url,
        "https://github.com/apps/gridopsbot/installations/new"
    );
    let settings = read("/api/v1/settings/ai").await?.json::<Value>().await?;
    assert_eq!(
        settings["github"]["appSettingsUrl"],
        "https://github.com/organizations/gridopsbot/settings/apps/gridopsbot/permissions"
    );
    Ok(())
}

#[tokio::test]
async fn run_controls_act_as_the_signed_in_user() -> Result<()> {
    let (github_url, seen) = fake_github().await?;
    let fixture = ApiFixture::start_with(&[
        ("GRIDOPS_GITHUB_API_URL", github_url),
        ("GITHUB_APP_ID", "1".into()),
        ("GITHUB_APP_PRIVATE_KEY", app_private_key()?),
    ])
    .await?;
    let database = fixture.database().await?;
    let now = gridops_core::now_millis();
    sqlx::query("INSERT INTO repositories (id,installation_id,owner,name,full_name,private,default_branch,html_url,last_synced_at,created_at,updated_at) VALUES (7,42,'fixture','app','fixture/app',0,'main','https://github.com/fixture/app',?,?,?)")
        .bind(now)
        .bind(now)
        .bind(now)
        .execute(&database)
        .await?;
    for run_id in 1..=3_i64 {
        sqlx::query("INSERT INTO workflow_runs (id,repository_id,workflow_name,run_number,event,status,head_sha,html_url,github_created_at,github_updated_at,created_at,updated_at) VALUES (?,7,'CI',?,'push','queued','abc','https://github.com/fixture/app/actions/runs',?,?,?,?)")
            .bind(run_id)
            .bind(run_id)
            .bind(now)
            .bind(now)
            .bind(now)
            .bind(now)
            .execute(&database)
            .await?;
    }
    let cancel = |run_id: i64| {
        fixture
            .client
            .post(format!(
                "{}/api/v1/workflow-runs/{run_id}/action",
                fixture.base_url
            ))
            .header(header::COOKIE, fixture.session_cookie().unwrap_or_default())
            .header(header::ORIGIN, &fixture.base_url)
            .json(&json!({ "action": "cancel" }))
            .send()
    };

    // The fixture user holds no GitHub token of their own, so the App acts.
    assert_eq!(cancel(1).await?.status(), StatusCode::OK);
    let vault = Vault::new([0; 32], SESSION_SECRET.as_bytes().to_vec());
    sqlx::query("UPDATE users SET access_token=? WHERE id='user-1'")
        .bind(vault.seal("user-token")?)
        .execute(&database)
        .await?;
    assert_eq!(cancel(2).await?.status(), StatusCode::OK);
    assert_eq!(cancel(3).await?.status(), StatusCode::OK);

    assert_eq!(
        *seen.lock().await,
        [
            (1, "Bearer installation-token".to_owned()),
            (2, "Bearer user-token".to_owned()),
            (3, "Bearer user-token".to_owned()),
            (3, "Bearer installation-token".to_owned()),
        ]
    );
    let actors = sqlx::query_scalar::<_, String>(
        "SELECT json_extract(metadata,'$.githubActor') FROM audit_events WHERE action='workflow_run.cancel' ORDER BY target_id",
    )
    .fetch_all(&database)
    .await?;
    assert_eq!(actors, ["app", "user", "app"]);
    Ok(())
}

#[tokio::test]
async fn backup_route_is_authenticated_and_migrations_preserve_contract_columns() -> Result<()> {
    let fixture = ApiFixture::start().await?;
    let unauthenticated = fixture
        .client
        .get(format!("{}/api/v1/backups/database", fixture.base_url))
        .send()
        .await?;
    assert_eq!(unauthenticated.status(), StatusCode::UNAUTHORIZED);

    let database = fixture.database().await?;
    let columns = sqlx::query("SELECT name FROM pragma_table_info('runner_pools') WHERE name IN ('provider','providers','configuration_version','provision_circuit_open') ORDER BY name")
        .fetch_all(&database)
        .await?
        .into_iter()
        .map(|row| row.get::<String, _>("name"))
        .collect::<Vec<_>>();
    assert_eq!(
        columns,
        [
            "configuration_version",
            "provider",
            "providers",
            "provision_circuit_open"
        ]
    );

    sqlx::query("UPDATE users SET role='admin' WHERE id='user-1'")
        .execute(&database)
        .await?;
    let backup = fixture
        .client
        .get(format!("{}/api/v1/backups/database", fixture.base_url))
        .header(header::COOKIE, fixture.session_cookie()?)
        .send()
        .await?;
    assert_eq!(backup.status(), StatusCode::OK);
    assert_eq!(
        backup.bytes().await?.get(..16),
        Some(&b"SQLite format 3\0"[..])
    );
    Ok(())
}

#[test]
fn shared_provisioning_contract_keeps_provider_labels_and_scale_targets_consistent() -> Result<()> {
    assert_eq!(scale_up_target(2, 1, 5, 1, 10), 6);
    assert_eq!(scale_up_target(2, 1, 5, 2, 10), 10);
    let docker_labels = runner_system_labels("docker")
        .into_iter()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let tart_labels = runner_system_labels("tart")
        .into_iter()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    assert_eq!(
        compatible_runner_provider(
            &["docker".into(), "tart".into()],
            &docker_labels,
            &["gridops".into()],
            false
        ),
        Some("docker".into())
    );
    assert_eq!(
        compatible_runner_provider(
            &["docker".into(), "tart".into()],
            &tart_labels,
            &["gridops".into()],
            false
        ),
        Some("tart".into())
    );
    assert_eq!(
        compatible_runner_provider(
            &["docker".into()],
            &["runs-on:macos".into()],
            &["gridops".into()],
            false
        ),
        None
    );

    // From the body a client sends, so an optional field added later needs no
    // change here (#409).
    let input: CreateRunnerPool = serde_json::from_value(json!({
        "installationId": 42,
        "repositoryId": null,
        "repositoryIds": [7],
        "name": "fixture-pool",
        "scope": "repository",
        "mode": "ephemeral",
        "provider": "docker",
        "providers": ["docker", "tart"],
        "labels": ["gridops"],
        "image": "fixture-image",
        "dockerImage": "fixture-image",
        "tartImage": "fixture-tart",
        "macosRuntime": "vm",
        "desiredCount": 2,
        "minCount": 0,
        "maxCount": 4,
        "autoscalingEnabled": true,
        "queueScaleFactor": 1,
        "idleTimeoutMinutes": 5,
        "cpuLimit": 2.0,
        "memoryLimitMb": 2_048,
        "runnerGroupId": 1,
    }))?;
    input.validate().map_err(|error| anyhow!(error))?;
    Ok(())
}

#[tokio::test]
async fn a_workflow_job_webhook_syncs_an_org_scope_repository_instead_of_rejecting_it() -> Result<()>
{
    // `fixture/unsynced-app` is never seeded into `repositories`: no pool has ever selected it
    // individually (an org-scope pool has no repository picker to do that), and GitHub never
    // sends `installation_repositories` for an "all repositories" install. Before this fix, every
    // `workflow_job`/`workflow_run` webhook for such a repo failed forever with "Repository ...
    // is not synced yet", because the handler only checked for the row instead of creating it
    // from the payload it already received.
    let fixture = ApiFixture::start().await?;
    let database = fixture.database().await?;

    let body = json!({
        "action": "queued",
        "installation": { "id": 42 },
        "repository": {
            "id": 99,
            "name": "unsynced-app",
            "full_name": "fixture/unsynced-app",
            "private": false,
            "archived": false,
            "default_branch": "main",
            "html_url": "https://github.com/fixture/unsynced-app",
        },
        "workflow_job": {
            "id": 5000,
            "run_id": 500,
            "run_attempt": 1,
            "workflow_name": "CI",
            "head_branch": "main",
            "head_sha": "abc123",
            "name": "build",
            "status": "queued",
            "labels": ["self-hosted-linux"],
            "html_url": "https://github.com/fixture/unsynced-app/actions/runs/500/job/5000",
            "created_at": "2026-10-25T00:00:00Z",
        },
    })
    .to_string();
    let signature = ApiFixture::webhook_signature(&body)?;

    let response = fixture
        .post_webhook_event("delivery-unsynced", "workflow_job", &body, &signature)
        .await?;
    assert_eq!(response.status(), StatusCode::ACCEPTED);

    assert_eq!(
        ApiFixture::settled_delivery(&database, "delivery-unsynced").await?,
        "processed"
    );

    let full_name =
        sqlx::query_scalar::<_, String>("SELECT full_name FROM repositories WHERE id=99")
            .fetch_one(&database)
            .await?;
    assert_eq!(full_name, "fixture/unsynced-app");

    let job_status =
        sqlx::query_scalar::<_, String>("SELECT status FROM workflow_jobs WHERE id=5000")
            .fetch_one(&database)
            .await?;
    assert_eq!(job_status, "queued");

    Ok(())
}

const DAY_MS: i64 = 24 * 60 * 60 * 1_000;

/// Inserts a repository under `installation_id`, plus one completed workflow
/// run per `(id, conclusion, completed_days_ago)` entry.
async fn seed_completed_runs(
    database: &SqlitePool,
    repository_id: i64,
    installation_id: i64,
    runs: &[(i64, &str, i64)],
) -> Result<()> {
    let now = gridops_core::now_millis();
    sqlx::query("INSERT INTO repositories (id,installation_id,owner,name,full_name,private,default_branch,html_url,last_synced_at,created_at,updated_at) VALUES (?,?,'fixture',?,?,0,'main','https://github.com/fixture/app',?,?,?)")
        .bind(repository_id)
        .bind(installation_id)
        .bind(format!("app-{repository_id}"))
        .bind(format!("fixture/app-{repository_id}"))
        .bind(now)
        .bind(now)
        .bind(now)
        .execute(database)
        .await?;
    let statements = runs
        .iter()
        .map(|(id, conclusion, completed_ago_days)| {
            format!(
                "INSERT INTO workflow_runs (id,repository_id,workflow_name,run_number,event,status,conclusion,head_sha,html_url,github_created_at,github_updated_at,created_at,updated_at,completed_at) VALUES ({id},{repository_id},'CI',{id},'push','completed','{conclusion}','abc','u',{now},{now},{now},{now},{completed});",
                completed = now - completed_ago_days * DAY_MS - 60_000,
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    sqlx::raw_sql(sqlx::AssertSqlSafe(statements))
        .execute(database)
        .await?;
    Ok(())
}

async fn overview_metrics(fixture: &ApiFixture) -> Result<Value> {
    let response = fixture
        .client
        .get(format!("{}/api/v1/overview", fixture.base_url))
        .header(header::COOKIE, fixture.session_cookie()?)
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = response.json().await?;
    Ok(body["metrics"].clone())
}

#[tokio::test]
async fn success_rate_ignores_skipped_cancelled_and_other_outcomes() -> Result<()> {
    let fixture = ApiFixture::start().await?;
    let database = fixture.database().await?;
    // Counted: 2 success, 1 failure. Everything else is not a verdict on the
    // runners or the workflows and must not move the number.
    seed_completed_runs(
        &database,
        7,
        42,
        &[
            (100, "success", 1),
            (101, "success", 2),
            (102, "failure", 3),
            (103, "skipped", 1),
            (104, "skipped", 2),
            (105, "cancelled", 1),
            (106, "cancelled", 4),
            (107, "action_required", 1),
            (108, "neutral", 1),
            (109, "stale", 1),
        ],
    )
    .await?;
    let metrics = overview_metrics(&fixture).await?;
    assert_eq!(metrics["successRate"], Value::from(66.7));
    assert_eq!(metrics["successRateRuns"], Value::from(3));
    assert_eq!(metrics["successRateWindowDays"], Value::from(7));
    Ok(())
}

#[tokio::test]
async fn success_rate_counts_failure_startup_failure_and_timed_out_against_it() -> Result<()> {
    let fixture = ApiFixture::start().await?;
    let database = fixture.database().await?;
    seed_completed_runs(
        &database,
        7,
        42,
        &[
            (100, "success", 1),
            (101, "failure", 1),
            (102, "startup_failure", 1),
            (103, "timed_out", 1),
        ],
    )
    .await?;
    let metrics = overview_metrics(&fixture).await?;
    assert_eq!(metrics["successRate"], Value::from(25.0));
    assert_eq!(metrics["successRateRuns"], Value::from(4));
    Ok(())
}

#[tokio::test]
async fn success_rate_window_is_seven_days_of_completed_at() -> Result<()> {
    let fixture = ApiFixture::start().await?;
    let database = fixture.database().await?;
    // 6 days old is in, 8 days old is out. The old successes would lift
    // the rate to 80% if the window leaked.
    seed_completed_runs(
        &database,
        7,
        42,
        &[
            (100, "success", 6),
            (101, "failure", 6),
            (102, "success", 8),
            (103, "success", 8),
            (104, "success", 8),
            (105, "success", 200),
        ],
    )
    .await?;
    let metrics = overview_metrics(&fixture).await?;
    assert_eq!(metrics["successRate"], Value::from(50.0));
    assert_eq!(metrics["successRateRuns"], Value::from(2));
    assert_eq!(metrics["successRateWindowDays"], Value::from(7));
    Ok(())
}

#[tokio::test]
async fn success_rate_is_null_when_no_runs_count() -> Result<()> {
    let fixture = ApiFixture::start().await?;
    let database = fixture.database().await?;
    // Only skipped, cancelled and out-of-window runs: nothing to report.
    seed_completed_runs(
        &database,
        7,
        42,
        &[
            (100, "skipped", 1),
            (101, "cancelled", 1),
            (102, "success", 45),
            (103, "failure", 45),
        ],
    )
    .await?;
    let metrics = overview_metrics(&fixture).await?;
    assert_eq!(metrics["successRate"], Value::Null);
    assert_eq!(metrics["successRateRuns"], Value::from(0));
    assert_eq!(metrics["successRateWindowDays"], Value::from(7));
    Ok(())
}

#[tokio::test]
async fn success_rate_only_counts_installations_the_user_can_access() -> Result<()> {
    let fixture = ApiFixture::start().await?;
    let database = fixture.database().await?;
    let now = gridops_core::now_millis();
    sqlx::query("INSERT INTO installations (id,account_id,account_login,account_type,target_type,repository_selection,created_at,updated_at) VALUES (43,43,'other','Organization','Organization','selected',?,?)")
        .bind(now)
        .bind(now)
        .execute(&database)
        .await?;
    seed_completed_runs(
        &database,
        7,
        42,
        &[(100, "success", 1), (101, "failure", 1)],
    )
    .await?;
    // The signed-in user has no access to installation 43; its runs must not
    // appear in either the rate or the run count.
    seed_completed_runs(
        &database,
        8,
        43,
        &[
            (200, "failure", 1),
            (201, "failure", 1),
            (202, "failure", 1),
        ],
    )
    .await?;
    let metrics = overview_metrics(&fixture).await?;
    assert_eq!(metrics["successRate"], Value::from(50.0));
    assert_eq!(metrics["successRateRuns"], Value::from(2));
    Ok(())
}

#[tokio::test]
async fn signed_out_overview_names_the_success_rate_window() -> Result<()> {
    let fixture = ApiFixture::start().await?;
    let response = fixture
        .client
        .get(format!("{}/api/v1/overview", fixture.base_url))
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = response.json().await?;
    assert_eq!(body["metrics"]["successRate"], Value::Null);
    assert_eq!(body["metrics"]["successRateRuns"], Value::from(0));
    assert_eq!(body["metrics"]["successRateWindowDays"], Value::from(7));
    Ok(())
}

/// Minutes before now, in epoch milliseconds.
fn minutes_ago(minutes: i64) -> i64 {
    gridops_core::now_millis() - minutes * 60_000
}

/// An organization pool on installation 42 carrying one label.
fn queued_jobs_pool(id: &str, label: &str, created_at: i64, max_count: i64) -> String {
    format!(
        "INSERT INTO runner_pools (id,installation_id,repository_id,name,scope,labels,image,max_count,autoscaling_enabled,created_at,updated_at)
          VALUES ('{id}',42,NULL,'{id}','organization','[\"{label}\"]','runner:latest',{max_count},1,{created_at},{created_at});"
    )
}

fn queued_jobs_runner(pool: &str, status: &str, busy: bool) -> String {
    format!(
        "INSERT INTO runners (id,pool_id,name,status,busy,created_at,updated_at)
          VALUES ('{pool}-{status}','{pool}','{pool}-{status}','{status}',{},1,1);",
        i64::from(busy)
    )
}

fn queued_job(id: i64, run: i64, name: &str, labels: &str, queued_minutes_ago: i64) -> String {
    let at = minutes_ago(queued_minutes_ago);
    format!(
        "INSERT INTO workflow_jobs (id,run_id,name,status,labels,html_url,created_at,updated_at)
          VALUES ({id},{run},'{name}','queued','{labels}','https://github.com/fixture/app/actions/runs/{run}/job/{id}',{at},{at});"
    )
}

async fn queued_jobs_page(fixture: &ApiFixture, query: &str) -> Result<Value> {
    let response = fixture
        .client
        .get(format!(
            "{}/api/v1/overview/queued-jobs{query}",
            fixture.base_url
        ))
        .header(header::COOKIE, fixture.session_cookie()?)
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::OK, "{query}");
    Ok(response.json().await?)
}

fn ids(page: &Value) -> Vec<i64> {
    page["items"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item["id"].as_i64())
                .collect()
        })
        .unwrap_or_default()
}

/// Repository 7 is the viewer's. Run 100 is unfinished, run 101 finished with a
/// job still listed as queued, run 102 belongs to an installation the viewer
/// can't see.
const QUEUED_JOBS_BASE: &str = r#"
    INSERT INTO installations (id,account_id,account_login,account_type,target_type,repository_selection,created_at,updated_at)
      VALUES (43,43,'stranger','Organization','Organization','selected',1,1);
    INSERT INTO repositories (id,installation_id,owner,name,full_name,private,default_branch,html_url,last_synced_at,created_at,updated_at)
      VALUES
      (7,42,'fixture','app','fixture/app',0,'main','https://github.com/fixture/app',1,1,1),
      (8,43,'stranger','secret','stranger/secret',0,'main','https://github.com/stranger/secret',1,1,1);
    INSERT INTO workflow_runs (id,repository_id,workflow_name,run_number,event,status,head_sha,html_url,github_created_at,github_updated_at,created_at,updated_at)
      VALUES
      (100,7,'CI',2,'push','queued','abc','https://github.com/fixture/app/actions/runs/100',2,2,2,2),
      (101,7,'Release',1,'push','completed','abd','https://github.com/fixture/app/actions/runs/101',1,1,1,1),
      (102,8,'Other',1,'push','queued','abe','https://github.com/stranger/secret/actions/runs/102',1,1,1,1);
"#;

#[tokio::test]
async fn queued_jobs_are_listed_with_the_pool_the_scaler_owns_them_for() -> Result<()> {
    let fixture = ApiFixture::start().await?;
    let database = fixture.database().await?;
    // 'full' (older) is at its limit, so jobs for 'shared' pass to 'spare'.
    // 'lane' has a runner starting, 'quiet' has room and nothing running, and
    // 'tight' has one pool at its limit with nowhere else to send its job.
    let pools = [
        queued_jobs_pool("full", "shared", 1, 1),
        queued_jobs_pool("spare", "shared", 2, 5),
        queued_jobs_pool("lane", "lane", 3, 5),
        queued_jobs_pool("quiet", "quiet", 4, 5),
        queued_jobs_pool("tight", "tight", 5, 1),
        queued_jobs_runner("full", "busy", true),
        queued_jobs_runner("lane", "starting", false),
        queued_jobs_runner("tight", "busy", true),
    ]
    .concat();
    let jobs = [
        queued_job(1, 100, "on-spare", r#"["self-hosted","shared"]"#, 120),
        queued_job(2, 100, "no-pool", r#"["self-hosted","gridops-ci"]"#, 90),
        queued_job(3, 100, "starting", r#"["self-hosted","lane"]"#, 60),
        queued_job(4, 100, "idle-room", r#"["self-hosted","quiet"]"#, 30),
        queued_job(5, 100, "stuck", r#"["self-hosted","tight"]"#, 10),
        // None of these count: a finished run, another installation's job,
        // and a job that is already running.
        queued_job(6, 101, "orphan", r#"["self-hosted","shared"]"#, 600),
        queued_job(7, 102, "foreign", r#"["self-hosted","shared"]"#, 600),
        "INSERT INTO workflow_jobs (id,run_id,name,status,labels,html_url,created_at,updated_at)
          VALUES (8,100,'running','in_progress','[\"self-hosted\"]','u',1,1);"
            .to_owned(),
    ]
    .concat();
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "{QUEUED_JOBS_BASE}{pools}{jobs}"
    )))
    .execute(&database)
    .await?;

    let page = queued_jobs_page(&fixture, "").await?;
    assert_eq!(page["authenticated"], true);
    // Longest-waiting first.
    assert_eq!(ids(&page), vec![1, 2, 3, 4, 5]);
    assert_eq!(page["total"], 5);
    let item = |id: i64| {
        page["items"]
            .as_array()
            .and_then(|items| items.iter().find(|item| item["id"] == id))
            .cloned()
            .unwrap_or_default()
    };
    let pool_and_reason = |id: i64| {
        let item = item(id);
        (
            item["matchedPool"]["id"].as_str().map(str::to_owned),
            item["waitingReason"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
        )
    };
    let expected = |pool: Option<&str>, reason: &str| (pool.map(str::to_owned), reason.to_owned());
    // Owned by 'spare' because 'full' has no room left.
    assert_eq!(
        pool_and_reason(1),
        expected(Some("spare"), "waiting_for_runner")
    );
    // No pool offers the label: listed, with no pool.
    assert_eq!(pool_and_reason(2), expected(None, "no_matching_pool"));
    assert!(item(2)["matchedPool"].is_null());
    assert_eq!(
        pool_and_reason(3),
        expected(Some("lane"), "runner_starting")
    );
    assert_eq!(
        pool_and_reason(4),
        expected(Some("quiet"), "waiting_for_runner")
    );
    // 'tight' has a busy runner at its maximum of one: no room for job 5.
    assert_eq!(
        pool_and_reason(5),
        expected(Some("tight"), "pool_at_capacity")
    );

    let first = item(1);
    assert_eq!(first["name"], "on-spare");
    assert_eq!(first["repository"], "fixture/app");
    assert_eq!(first["workflow"], "CI");
    assert_eq!(first["runId"], 100);
    assert_eq!(
        first["runUrl"],
        "https://github.com/fixture/app/actions/runs/100"
    );
    assert_eq!(first["labels"], json!(["self-hosted", "shared"]));
    assert_eq!(first["matchedPool"]["name"], "spare");
    let age = first["ageSeconds"].as_i64().unwrap_or_default();
    assert!((7_200..7_260).contains(&age), "age {age}");

    // The headline count and the list use one filter, so they agree.
    let overview = fixture
        .client
        .get(format!("{}/api/v1/overview", fixture.base_url))
        .header(header::COOKIE, fixture.session_cookie()?)
        .send()
        .await?
        .json::<Value>()
        .await?;
    assert_eq!(overview["metrics"]["queuedJobs"], page["total"]);
    assert_eq!(overview["metrics"]["queuedJobs"], 5);
    assert_eq!(
        overview["slo"]["alerts"][0]["href"], "/queued-jobs",
        "the waiting alert opens this list"
    );
    Ok(())
}

#[tokio::test]
async fn queued_jobs_page_through_and_belong_to_the_viewers_installations() -> Result<()> {
    let fixture = ApiFixture::start().await?;
    let database = fixture.database().await?;
    let jobs = (1..=5)
        .map(|id| {
            queued_job(
                id,
                100,
                &format!("job-{id}"),
                r#"["self-hosted"]"#,
                100 - id * 10,
            )
        })
        .collect::<String>();
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!("{QUEUED_JOBS_BASE}{jobs}")))
        .execute(&database)
        .await?;

    let first = queued_jobs_page(&fixture, "?perPage=2").await?;
    assert_eq!(
        (ids(&first), first["total"].clone()),
        (vec![1, 2], json!(5))
    );
    assert_eq!(
        (first["page"].clone(), first["perPage"].clone()),
        (json!(1), json!(2))
    );
    let second = queued_jobs_page(&fixture, "?perPage=2&page=2").await?;
    assert_eq!(ids(&second), vec![3, 4]);
    let last = queued_jobs_page(&fixture, "?perPage=2&page=3").await?;
    assert_eq!(ids(&last), vec![5]);
    // A page past the end shows the last one.
    let beyond = queued_jobs_page(&fixture, "?perPage=2&page=99").await?;
    assert_eq!((ids(&beyond), beyond["page"].clone()), (vec![5], json!(3)));

    // Without access to the installation the jobs are not listed or counted.
    sqlx::query("DELETE FROM user_installations WHERE user_id='user-1'")
        .execute(&database)
        .await?;
    let hidden = queued_jobs_page(&fixture, "").await?;
    assert_eq!(
        (hidden["total"].clone(), ids(&hidden)),
        (json!(0), Vec::new())
    );
    let overview = fixture
        .client
        .get(format!("{}/api/v1/overview", fixture.base_url))
        .header(header::COOKIE, fixture.session_cookie()?)
        .send()
        .await?
        .json::<Value>()
        .await?;
    assert_eq!(overview["metrics"]["queuedJobs"], 0);
    Ok(())
}

#[tokio::test]
async fn queued_jobs_need_a_session_and_an_empty_queue_lists_nothing() -> Result<()> {
    let fixture = ApiFixture::start().await?;

    let signed_out = fixture
        .client
        .get(format!("{}/api/v1/overview/queued-jobs", fixture.base_url))
        .send()
        .await?;
    assert_eq!(signed_out.status(), StatusCode::OK);
    let body: Value = signed_out.json().await?;
    assert_eq!(body["authenticated"], false);
    assert_eq!(
        (body["items"].clone(), body["total"].clone()),
        (json!([]), json!(0))
    );

    // A cookie that doesn't verify is not a session.
    let forged = fixture
        .client
        .get(format!("{}/api/v1/overview/queued-jobs", fixture.base_url))
        .header(header::COOKIE, "gridops_session=forged.token")
        .send()
        .await?;
    assert_eq!(forged.json::<Value>().await?["authenticated"], false);

    let empty = queued_jobs_page(&fixture, "").await?;
    assert_eq!(empty["authenticated"], true);
    assert_eq!(
        (empty["items"].clone(), empty["total"].clone()),
        (json!([]), json!(0))
    );
    Ok(())
}

#[tokio::test]
async fn a_queued_jobs_pool_the_viewer_cannot_fully_see_is_not_named() -> Result<()> {
    let fixture = ApiFixture::start().await?;
    let database = fixture.database().await?;
    // 'mixed' serves repository 7 and also repository 8, which belongs to an
    // installation the viewer can't see.
    let setup = format!(
        "{QUEUED_JOBS_BASE}{}{}",
        "INSERT INTO runner_pools (id,installation_id,repository_id,name,scope,labels,image,max_count,autoscaling_enabled,created_at,updated_at)
          VALUES ('mixed',42,7,'mixed','repository','[\"mixed\"]','runner:latest',5,1,1,1);
         INSERT INTO runner_pool_repositories (pool_id,repository_id,created_at) VALUES ('mixed',7,1),('mixed',8,1);",
        queued_job(1, 100, "build", r#"["self-hosted","mixed"]"#, 5),
    );
    sqlx::raw_sql(sqlx::AssertSqlSafe(setup))
        .execute(&database)
        .await?;

    let page = queued_jobs_page(&fixture, "").await?;
    assert_eq!(ids(&page), vec![1]);
    assert!(page["items"][0]["matchedPool"].is_null());
    assert_eq!(page["items"][0]["waitingReason"], "pool_not_visible");
    Ok(())
}

/// What the Overview tiles are built from; see [`partitions`].
async fn overview_of(fixture: &ApiFixture) -> Result<Value> {
    let response = fixture
        .client
        .get(format!("{}/api/v1/overview", fixture.base_url))
        .header(header::COOKIE, fixture.session_cookie()?)
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    Ok(response.json().await?)
}

fn count(value: &Value) -> i64 {
    value.as_i64().unwrap_or(-1_000_000)
}

/// The invariants the Overview tiles hold for any data: the runner states
/// add up to the Runners headline, waiting plus manual plus unmatched add up
/// to the Queued headline, and the pool rows plus the unmatched line add up to
/// it too. A job only a manual-mode pool can run is in that pool's row, as the
/// Queued jobs list names that pool for it.
fn assert_tiles_partition(body: &Value) {
    let metrics = &body["metrics"];
    assert_eq!(
        count(&metrics["runners"]),
        count(&metrics["busy"])
            + count(&metrics["idle"])
            + count(&metrics["starting"])
            + count(&metrics["unavailable"]),
        "runners = busy + idle + starting + unavailable: {metrics}"
    );
    assert_eq!(
        count(&metrics["online"]),
        count(&metrics["busy"]) + count(&metrics["idle"]),
        "online keeps meaning busy + idle: {metrics}"
    );
    assert_eq!(
        count(&metrics["queuedJobs"]),
        count(&metrics["queuedWaiting"])
            + count(&metrics["queuedManual"])
            + count(&metrics["queuedUnmatched"]),
        "queued = waiting + manual + unmatched: {metrics}"
    );
    let in_pool_rows: i64 = body["pools"]
        .as_array()
        .map(|pools| pools.iter().map(|pool| count(&pool["queue"])).sum())
        .unwrap_or(-1_000_000);
    assert_eq!(
        in_pool_rows + count(&body["queue"]["otherPools"]),
        count(&metrics["queuedWaiting"]) + count(&metrics["queuedManual"]),
        "pool rows hold every job some pool can run: {body}"
    );
    assert_eq!(
        count(&body["queue"]["unmatched"]),
        count(&metrics["queuedUnmatched"]),
        "the unmatched line is the unmatched hint"
    );
    assert_eq!(
        in_pool_rows + count(&body["queue"]["otherPools"]) + count(&body["queue"]["unmatched"]),
        count(&metrics["queuedJobs"]),
        "served + unmatched = the Queued tile"
    );
}

const DASHBOARD_REPOSITORIES: &str = r#"
    INSERT INTO repositories (id,installation_id,owner,name,full_name,private,default_branch,html_url,last_synced_at,created_at,updated_at)
      VALUES (7,42,'fixture','app','fixture/app',0,'main','https://github.com/fixture/app',1,1,1);
"#;

/// An organization-scoped Docker pool of installation 42.
fn org_pool(id: &str, labels: &str, extra_columns: &str) -> String {
    format!(
        "INSERT INTO runner_pools (id,installation_id,name,scope,provider,providers,labels,image,docker_image,tart_image,autoscaling_enabled,max_count,created_at,updated_at{columns_header})
           VALUES ('{id}',42,'{id}','organization','docker','[\"docker\"]','{labels}','runner:latest','runner:latest','base',1,10,1,1{values});",
        columns_header = if extra_columns.is_empty() { "" } else { ",paused,provision_circuit_open" },
        values = if extra_columns.is_empty() { String::new() } else { format!(",{extra_columns}") },
    )
}

fn runner(id: &str, pool: &str, status: &str, busy: i64, deleted: bool) -> String {
    format!(
        "INSERT INTO runners (id,pool_id,name,provider,status,busy,deleted_at,created_at,updated_at)
           VALUES ('{id}','{pool}','{id}','docker','{status}',{busy},{deleted},1,1);",
        deleted = if deleted { "5" } else { "NULL" },
    )
}

fn job(id: i64, run: i64, status: &str, labels: &str, created_at: i64) -> String {
    format!(
        "INSERT INTO workflow_jobs (id,run_id,name,status,labels,html_url,created_at,updated_at)
           VALUES ({id},{run},'job-{id}','{status}','{labels}','https://github.com/fixture/app/actions/runs/{run}/job/{id}',{created_at},{created_at});"
    )
}

const QUEUED_RUN: &str = "INSERT INTO workflow_runs (id,repository_id,workflow_name,run_number,event,status,head_sha,html_url,github_created_at,github_updated_at,created_at,updated_at)
  VALUES (100,7,'CI',1,'push','queued','abc','https://github.com/fixture/app/actions/runs/100',2,2,2,2);";

async fn seed(database: &SqlitePool, statements: &[String]) -> Result<()> {
    let sql = statements.join("\n");
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
        .execute(database)
        .await?;
    Ok(())
}

#[tokio::test]
async fn overview_tiles_split_a_live_shaped_fleet_into_parts_that_add_up() -> Result<()> {
    let fixture = ApiFixture::start().await?;
    let database = fixture.database().await?;
    // Nine runners that count: four busy, one idle, one starting, and three
    // that cannot take a job. A tenth was deleted and counts nowhere.
    // Eight queued jobs: four ask for a label no pool has, four for the
    // platform label every Linux runner takes.
    let mut statements = vec![
        DASHBOARD_REPOSITORIES.to_owned(),
        org_pool("linux", "[\"linux-pool\"]", ""),
        QUEUED_RUN.to_owned(),
    ];
    for index in 0..4 {
        statements.push(runner(&format!("busy-{index}"), "linux", "busy", 1, false));
    }
    statements.push(runner("idle", "linux", "online", 0, false));
    statements.push(runner("starting", "linux", "starting", 0, false));
    statements.push(runner("paused", "linux", "paused", 0, false));
    statements.push(runner("stopped", "linux", "stopped", 0, false));
    statements.push(runner("failed", "linux", "failed", 0, false));
    statements.push(runner("gone", "linux", "deleted", 0, true));
    for index in 0..4 {
        statements.push(job(
            1000 + index,
            100,
            "queued",
            "[\"self-hosted\",\"linux\",\"gridops-ci\"]",
            10 + index,
        ));
        statements.push(job(
            2000 + index,
            100,
            "queued",
            "[\"self-hosted-linux\"]",
            100 + index,
        ));
    }
    seed(&database, &statements).await?;

    let body = overview_of(&fixture).await?;
    assert_tiles_partition(&body);
    let metrics = &body["metrics"];
    assert_eq!(metrics["runners"], 9);
    assert_eq!(metrics["busy"], 4);
    assert_eq!(metrics["idle"], 1);
    assert_eq!(metrics["starting"], 1);
    assert_eq!(metrics["unavailable"], 3);
    assert_eq!(metrics["online"], 5);
    assert_eq!(metrics["queuedJobs"], 8);
    assert_eq!(metrics["queuedWaiting"], 4);
    assert_eq!(metrics["queuedUnmatched"], 4);
    assert_eq!(body["pools"][0]["queue"], 4);
    assert_eq!(body["queue"]["unmatched"], 4);
    assert_eq!(
        body["queue"]["missingLabels"],
        json!([{ "labels": ["gridops-ci"], "jobs": 4 }])
    );
    let alerts = body["slo"]["alerts"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let titles = alerts
        .iter()
        .map(|alert| alert["title"].as_str().unwrap_or_default().to_owned())
        .collect::<Vec<_>>();
    assert!(
        titles.contains(&"4 jobs need `gridops-ci`; no pool has it".to_owned()),
        "{titles:?}"
    );
    let unmatched = alerts
        .iter()
        .find(|alert| {
            alert["title"]
                .as_str()
                .is_some_and(|title| title.contains("gridops-ci"))
        })
        .cloned()
        .unwrap_or_default();
    assert_eq!(unmatched["level"], "error");
    assert_eq!(unmatched["href"], "/queued-jobs");

    // The Queued jobs page splits the same way: as many rows as the headline,
    // of which as many have no matching pool as the hint says.
    let list: Value = fixture
        .client
        .get(format!(
            "{}/api/v1/overview/queued-jobs?perPage=100",
            fixture.base_url
        ))
        .header(header::COOKIE, fixture.session_cookie()?)
        .send()
        .await?
        .json()
        .await?;
    let rows = list["items"].as_array().cloned().unwrap_or_default();
    assert_eq!(count(&list["total"]), count(&metrics["queuedJobs"]));
    assert_eq!(
        count(&Value::from(rows.len())),
        count(&metrics["queuedJobs"])
    );
    let without_pool = rows
        .iter()
        .filter(|row| row["waitingReason"] == "no_matching_pool")
        .count();
    assert_eq!(
        count(&Value::from(without_pool)),
        count(&metrics["queuedUnmatched"])
    );
    Ok(())
}

#[tokio::test]
async fn a_job_asking_for_a_platform_no_pool_runs_is_flagged_with_that_label() -> Result<()> {
    // Issue #32: a job asking for `self-hosted-macos` when only a Linux pool
    // exists can never run. It is named with the label it is missing, in the
    // Overview and in the queued-jobs list, and no pool scales for it.
    let fixture = ApiFixture::start().await?;
    let database = fixture.database().await?;
    seed(
        &database,
        &[
            DASHBOARD_REPOSITORIES.to_owned(),
            org_pool("linux", "[\"linux-pool\"]", ""),
            // Carries `paused-only`, but is paused, so it serves nothing.
            org_pool("stopped", "[\"paused-only\"]", "1,0"),
            QUEUED_RUN.to_owned(),
            job(
                3001,
                100,
                "queued",
                "[\"self-hosted\",\"self-hosted-macos\"]",
                10,
            ),
            job(3002, 100, "queued", "[\"self-hosted\",\"Windows\"]", 20),
            job(
                3003,
                100,
                "queued",
                "[\"self-hosted\",\"linux\",\"linux-pool\"]",
                30,
            ),
            job(3004, 100, "queued", "[\"self-hosted\",\"paused-only\"]", 40),
        ],
    )
    .await?;

    let body = overview_of(&fixture).await?;
    assert_tiles_partition(&body);
    assert_eq!(body["metrics"]["queuedJobs"], 4);
    assert_eq!(body["metrics"]["queuedWaiting"], 1);
    assert_eq!(body["metrics"]["queuedUnmatched"], 3);
    assert_eq!(
        body["queue"]["missingLabels"],
        // Ties are ordered by label, upper case first.
        json!([
            { "labels": ["Windows"], "jobs": 1 },
            { "labels": ["self-hosted-macos"], "jobs": 1 },
        ])
    );
    let titles = body["slo"]["alerts"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|alert| alert["title"].as_str().unwrap_or_default().to_owned())
        .collect::<Vec<_>>();
    for expected in [
        "1 job needs `self-hosted-macos`; no pool has it",
        "1 job needs `Windows`; no pool has it",
        // The paused pool's label exists, so that job only has no pool free.
        "1 job has no available pool",
    ] {
        assert!(titles.contains(&expected.to_owned()), "{titles:?}");
    }

    let list = queued_jobs_page(&fixture, "?perPage=100").await?;
    let item = |id: i64| {
        list["items"]
            .as_array()
            .and_then(|items| items.iter().find(|item| item["id"] == id))
            .cloned()
            .unwrap_or_default()
    };
    assert_eq!(item(3001)["waitingReason"], "no_matching_pool");
    assert_eq!(item(3001)["missingLabels"], json!(["self-hosted-macos"]));
    assert_eq!(item(3002)["waitingReason"], "no_matching_pool");
    assert_eq!(item(3002)["missingLabels"], json!(["Windows"]));
    // A job a pool serves is missing nothing.
    assert_eq!(item(3003)["matchedPool"]["id"], "linux");
    assert_eq!(item(3003)["missingLabels"], json!([]));
    // No pool free, but no label missing either.
    assert_eq!(item(3004)["waitingReason"], "no_matching_pool");
    assert_eq!(item(3004)["missingLabels"], json!([]));

    // Autoscaling ignores the unmatched jobs: the Linux pool counts only the
    // one job it can run, and the paused pool counts none.
    assert_eq!(
        gridops_core::assigned_queued_jobs(&database, "linux").await?,
        1
    );
    assert_eq!(
        gridops_core::assigned_queued_jobs(&database, "stopped").await?,
        0
    );
    Ok(())
}

#[tokio::test]
async fn busy_follows_the_runner_status_not_the_busy_flag() -> Result<()> {
    let fixture = ApiFixture::start().await?;
    let database = fixture.database().await?;
    seed(
        &database,
        &[
            org_pool("linux", "[]", ""),
            // A paused runner that still carries the busy flag is unavailable.
            runner("paused-busy", "linux", "paused", 1, false),
            runner("failed-busy", "linux", "failed", 1, false),
            runner("busy", "linux", "busy", 1, false),
            // The two online spellings split by the busy flag.
            runner("online-working", "linux", "online", 1, false),
            runner("online-free", "linux", "online", 0, false),
            runner("idle-free", "linux", "idle", 0, false),
            runner("starting", "linux", "starting", 0, false),
            runner("odd", "linux", "something-new", 0, false),
        ],
    )
    .await?;

    let body = overview_of(&fixture).await?;
    assert_tiles_partition(&body);
    let metrics = &body["metrics"];
    assert_eq!(metrics["runners"], 8);
    assert_eq!(metrics["busy"], 2);
    assert_eq!(metrics["idle"], 2);
    assert_eq!(metrics["starting"], 1);
    assert_eq!(metrics["unavailable"], 3);
    Ok(())
}

#[tokio::test]
async fn two_org_pools_share_the_queue_instead_of_each_counting_all_of_it() -> Result<()> {
    let fixture = ApiFixture::start().await?;
    let database = fixture.database().await?;
    let mut statements = vec![
        DASHBOARD_REPOSITORIES.to_owned(),
        org_pool("alpha", "[\"shared\"]", ""),
        org_pool("beta", "[\"shared\"]", ""),
        QUEUED_RUN.to_owned(),
    ];
    for index in 0..3 {
        statements.push(job(1000 + index, 100, "queued", "[\"shared\"]", 10 + index));
    }
    seed(&database, &statements).await?;

    let body = overview_of(&fixture).await?;
    assert_tiles_partition(&body);
    assert_eq!(body["metrics"]["queuedJobs"], 3);
    assert_eq!(body["metrics"]["queuedWaiting"], 3);
    assert_eq!(body["metrics"]["queuedUnmatched"], 0);
    let per_pool = body["pools"]
        .as_array()
        .map(|pools| pools.iter().map(|pool| count(&pool["queue"])).sum::<i64>());
    assert_eq!(per_pool, Some(3), "{}", body["pools"]);
    Ok(())
}

#[tokio::test]
async fn jobs_whose_only_matching_pools_are_paused_or_tripped_have_no_matching_pool() -> Result<()>
{
    let fixture = ApiFixture::start().await?;
    let database = fixture.database().await?;
    seed(
        &database,
        &[
            DASHBOARD_REPOSITORIES.to_owned(),
            org_pool("paused-pool", "[\"needs-paused\"]", "1,0"),
            org_pool("tripped-pool", "[\"needs-tripped\"]", "0,1"),
            org_pool("live-pool", "[\"needs-live\"]", "0,0"),
            QUEUED_RUN.to_owned(),
            job(1000, 100, "queued", "[\"needs-paused\"]", 10),
            job(1001, 100, "queued", "[\"needs-paused\"]", 11),
            job(1002, 100, "queued", "[\"needs-tripped\"]", 12),
            job(1003, 100, "queued", "[\"needs-live\"]", 13),
        ],
    )
    .await?;

    let body = overview_of(&fixture).await?;
    assert_tiles_partition(&body);
    let metrics = &body["metrics"];
    assert_eq!(metrics["queuedJobs"], 4);
    assert_eq!(metrics["queuedWaiting"], 1);
    assert_eq!(metrics["queuedUnmatched"], 3);
    let live = body["pools"]
        .as_array()
        .and_then(|pools| pools.iter().find(|pool| pool["id"] == "live-pool"))
        .cloned()
        .unwrap_or_default();
    assert_eq!(live["queue"], 1);
    // Every label exists on some pool, so none is reported as missing; the
    // alert says the jobs have no available pool instead.
    assert_eq!(body["queue"]["missingLabels"], json!([]));
    let titles = body["slo"]["alerts"]
        .as_array()
        .map(|alerts| {
            alerts
                .iter()
                .filter_map(|alert| alert["title"].as_str())
                .collect::<Vec<_>>()
                .join("|")
        })
        .unwrap_or_default();
    assert!(titles.contains("3 jobs have no available pool"), "{titles}");
    Ok(())
}

/// The run page's word on each pool for a queued job, by pool id: its status
/// and whether it is the pool the job is counted for.
fn run_page_pools(run: &Value, job_id: i64) -> std::collections::BTreeMap<String, (String, bool)> {
    run["jobs"]
        .as_array()
        .and_then(|jobs| jobs.iter().find(|job| job["id"] == job_id))
        .and_then(|job| job["diagnosis"]["candidates"].as_array())
        .map(|candidates| {
            candidates
                .iter()
                .map(|candidate| {
                    (
                        candidate["id"].as_str().unwrap_or_default().to_owned(),
                        (
                            candidate["status"].as_str().unwrap_or_default().to_owned(),
                            candidate["owner"].as_bool().unwrap_or(false),
                        ),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The run page and the Queued jobs list name the same pool for every queued
/// job (or both name none), and the run page never calls a pool that doesn't
/// count the job ready.
fn assert_run_page_agrees_with_queue(run: &Value, list: &Value) {
    for item in list["items"].as_array().cloned().unwrap_or_default() {
        let id = item["id"].as_i64().unwrap_or_default();
        let pools = run_page_pools(run, id);
        let owners = pools
            .iter()
            .filter(|(_, (_, owner))| *owner)
            .map(|(pool, _)| pool.clone())
            .collect::<Vec<_>>();
        let listed = item["matchedPool"]["id"]
            .as_str()
            .map(ToOwned::to_owned)
            .into_iter()
            .collect::<Vec<_>>();
        assert_eq!(owners, listed, "job {id}: run page {pools:?}, list {item}");
        for (pool, (status, owner)) in &pools {
            assert!(
                *owner || status != "ready",
                "job {id}: {pool} is called ready but doesn't count the job: {pools:?}"
            );
        }
    }
}

async fn run_detail(fixture: &ApiFixture, run_id: i64) -> Result<Value> {
    let response = fixture
        .client
        .get(format!(
            "{}/api/v1/workflow-runs/{run_id}",
            fixture.base_url
        ))
        .header(header::COOKIE, fixture.session_cookie()?)
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    Ok(response.json().await?)
}

/// #63: a manual-mode pool's labels match a job, but nothing starts a runner
/// for it. The run page said the pool matched and had headroom; the Overview
/// counted the job as having no matching pool. Both now say what happens: the
/// job is the manual pool's, and it waits for one of that pool's own runners.
#[tokio::test]
async fn a_job_only_a_manual_pool_can_run_is_neither_unmatched_nor_promised_a_runner() -> Result<()>
{
    let fixture = ApiFixture::start().await?;
    let database = fixture.database().await?;
    seed(
        &database,
        &[
            DASHBOARD_REPOSITORIES.to_owned(),
            org_pool("manual-pool", "[\"needs-manual\",\"shared\"]", ""),
            org_pool("live-pool", "[\"needs-live\",\"shared\"]", ""),
            org_pool("paused-pool", "[\"needs-paused\"]", "1,0"),
            org_pool("tripped-pool", "[\"needs-tripped\"]", "0,1"),
            "UPDATE runner_pools SET autoscaling_enabled=0 WHERE id='manual-pool';".to_owned(),
            QUEUED_RUN.to_owned(),
            job(
                1000,
                100,
                "queued",
                "[\"self-hosted\",\"needs-manual\"]",
                10,
            ),
            job(1001, 100, "queued", "[\"needs-live\"]", 11),
            job(1002, 100, "queued", "[\"nobody-has-this\"]", 12),
            job(1003, 100, "queued", "[\"needs-paused\"]", 13),
            job(1004, 100, "queued", "[\"needs-tripped\"]", 14),
            // Both a manual and an autoscaling pool can run it: the
            // autoscaling one starts a runner, so it is that pool's.
            job(1005, 100, "queued", "[\"shared\"]", 15),
        ],
    )
    .await?;

    let body = overview_of(&fixture).await?;
    assert_tiles_partition(&body);
    let metrics = &body["metrics"];
    assert_eq!(metrics["queuedJobs"], 6);
    assert_eq!(metrics["queuedWaiting"], 2);
    assert_eq!(metrics["queuedManual"], 1);
    assert_eq!(metrics["queuedUnmatched"], 3);
    let row = |id: &str| {
        body["pools"]
            .as_array()
            .and_then(|pools| pools.iter().find(|pool| pool["id"] == id))
            .map(|pool| pool["queue"].clone())
            .unwrap_or_default()
    };
    assert_eq!(row("manual-pool"), 1);
    assert_eq!(row("live-pool"), 2);
    let titles = body["slo"]["alerts"]
        .as_array()
        .map(|alerts| {
            alerts
                .iter()
                .filter_map(|alert| alert["title"].as_str())
                .collect::<Vec<_>>()
                .join("|")
        })
        .unwrap_or_default();
    // The paused and tripped pools' jobs; the manual pool's job is not one.
    assert!(titles.contains("2 jobs have no available pool"), "{titles}");

    let list = queued_jobs_page(&fixture, "?perPage=100").await?;
    let item = |id: i64| {
        list["items"]
            .as_array()
            .and_then(|items| items.iter().find(|item| item["id"] == id))
            .cloned()
            .unwrap_or_default()
    };
    assert_eq!(item(1000)["matchedPool"]["id"], "manual-pool");
    assert_eq!(item(1000)["waitingReason"], "manual_pool");
    assert_eq!(item(1005)["matchedPool"]["id"], "live-pool");
    assert_eq!(item(1002)["waitingReason"], "no_matching_pool");

    let run = run_detail(&fixture, 100).await?;
    assert_run_page_agrees_with_queue(&run, &list);
    let status = |job: i64, pool: &str| {
        run_page_pools(&run, job)
            .get(pool)
            .map(|(status, _)| status.clone())
            .unwrap_or_default()
    };
    assert_eq!(status(1000, "manual-pool"), "manual");
    assert_eq!(status(1000, "live-pool"), "incompatible");
    assert_eq!(status(1001, "live-pool"), "ready");
    assert_eq!(status(1001, "manual-pool"), "incompatible");
    assert_eq!(status(1003, "paused-pool"), "paused");
    assert_eq!(status(1004, "tripped-pool"), "circuit_open");
    assert_eq!(status(1005, "live-pool"), "ready");
    assert_eq!(status(1005, "manual-pool"), "manual");
    let summary = |job: i64| {
        run["jobs"]
            .as_array()
            .and_then(|jobs| jobs.iter().find(|item| item["id"] == job))
            .and_then(|item| item["diagnosis"]["summary"].as_str())
            .unwrap_or_default()
            .to_owned()
    };
    let manual = summary(1000);
    assert!(manual.contains("manual"), "{manual}");
    assert!(manual.contains("does not start"), "{manual}");
    assert!(!manual.contains("headroom"), "{manual}");
    Ok(())
}

/// #409: a manual pool's runners have its plain labels, so for a job that asks
/// for its run's label the run page must not say it waits for one of them.
#[tokio::test]
async fn the_run_page_promises_no_manual_pool_runner_to_a_per_run_job() -> Result<()> {
    let fixture = ApiFixture::start().await?;
    let database = fixture.database().await?;
    seed(
        &database,
        &[
            DASHBOARD_REPOSITORIES.to_owned(),
            org_pool("manual-pool", "[\"needs-manual\"]", ""),
            "UPDATE runner_pools SET autoscaling_enabled=0 WHERE id='manual-pool';".to_owned(),
            runner("idle", "manual-pool", "online", 0, false),
            QUEUED_RUN.to_owned(),
            job(1000, 100, "queued", "[\"needs-manual--run-100\"]", 10),
        ],
    )
    .await?;

    let run = run_detail(&fixture, 100).await?;
    assert_eq!(
        run_page_pools(&run, 1000).get("manual-pool"),
        Some(&("manual".to_owned(), true))
    );
    let summary = run["jobs"][0]["diagnosis"]["summary"]
        .as_str()
        .unwrap_or_default();
    assert!(
        summary.contains("until autoscaling is turned on"),
        "{summary}"
    );
    assert!(!summary.contains("to be free"), "{summary}");
    Ok(())
}

#[tokio::test]
async fn the_queued_tile_counts_every_waiting_status_and_skips_finished_runs() -> Result<()> {
    let fixture = ApiFixture::start().await?;
    let database = fixture.database().await?;
    seed(
        &database,
        &[
            DASHBOARD_REPOSITORIES.to_owned(),
            org_pool("linux", "[\"shared\"]", ""),
            QUEUED_RUN.to_owned(),
            "INSERT INTO workflow_runs (id,repository_id,workflow_name,run_number,event,status,conclusion,head_sha,html_url,github_created_at,github_updated_at,created_at,updated_at)
               VALUES (101,7,'Release',2,'push','completed','success','abd','https://github.com/fixture/app/actions/runs/101',1,1,1,1);".to_owned(),
            job(1000, 100, "queued", "[\"shared\"]", 10),
            job(1001, 100, "waiting", "[\"shared\"]", 11),
            job(1002, 100, "pending", "[\"shared\"]", 12),
            job(1003, 100, "requested", "[\"shared\"]", 13),
            job(1004, 100, "in_progress", "[\"shared\"]", 14),
            job(1005, 100, "completed", "[\"shared\"]", 15),
            // A job still listed as queued in a finished run never runs.
            job(1010, 101, "queued", "[\"shared\"]", 16),
        ],
    )
    .await?;

    let body = overview_of(&fixture).await?;
    assert_tiles_partition(&body);
    assert_eq!(body["metrics"]["queuedJobs"], 4);
    assert_eq!(body["metrics"]["queuedWaiting"], 4);
    assert_eq!(body["metrics"]["queuedUnmatched"], 0);
    assert_eq!(body["pools"][0]["queue"], 4);
    Ok(())
}

#[tokio::test]
async fn the_tiles_only_count_what_the_viewer_has_access_to() -> Result<()> {
    let fixture = ApiFixture::start().await?;
    let database = fixture.database().await?;
    // Installation 43 belongs to someone else: its pool, runners and jobs
    // must stay out of every number.
    seed(
        &database,
        &[
            DASHBOARD_REPOSITORIES.to_owned(),
            org_pool("mine", "[\"shared\"]", ""),
            runner("mine-idle", "mine", "online", 0, false),
            QUEUED_RUN.to_owned(),
            job(1000, 100, "queued", "[\"shared\"]", 10),
            "INSERT INTO installations (id,account_id,account_login,account_type,target_type,repository_selection,created_at,updated_at)
               VALUES (43,43,'other','Organization','Organization','selected',1,1);
             INSERT INTO repositories (id,installation_id,owner,name,full_name,private,default_branch,html_url,last_synced_at,created_at,updated_at)
               VALUES (8,43,'other','app','other/app',0,'main','https://github.com/other/app',1,1,1);
             INSERT INTO runner_pools (id,installation_id,name,scope,provider,providers,labels,image,docker_image,tart_image,autoscaling_enabled,max_count,created_at,updated_at)
               VALUES ('theirs',43,'theirs','organization','docker','[\"docker\"]','[\"shared\"]','runner:latest','runner:latest','base',1,10,1,1);
             INSERT INTO runners (id,pool_id,name,provider,status,busy,created_at,updated_at)
               VALUES ('theirs-busy','theirs','theirs-busy','docker','busy',1,1,1);
             INSERT INTO workflow_runs (id,repository_id,workflow_name,run_number,event,status,head_sha,html_url,github_created_at,github_updated_at,created_at,updated_at)
               VALUES (200,8,'CI',1,'push','queued','abc','https://github.com/other/app/actions/runs/200',2,2,2,2);".to_owned(),
            job(2000, 200, "queued", "[\"shared\"]", 10),
            job(2001, 200, "queued", "[\"nobody-has-this\"]", 11),
        ],
    )
    .await?;

    let body = overview_of(&fixture).await?;
    assert_tiles_partition(&body);
    let metrics = &body["metrics"];
    assert_eq!(metrics["runners"], 1);
    assert_eq!(metrics["idle"], 1);
    assert_eq!(metrics["busy"], 0);
    assert_eq!(metrics["queuedJobs"], 1);
    assert_eq!(metrics["queuedWaiting"], 1);
    assert_eq!(metrics["queuedUnmatched"], 0);
    assert_eq!(body["pools"].as_array().map(Vec::len), Some(1));
    Ok(())
}

#[tokio::test]
async fn an_empty_instance_partitions_into_zeros() -> Result<()> {
    let fixture = ApiFixture::start().await?;
    let body = overview_of(&fixture).await?;
    assert_tiles_partition(&body);
    assert_eq!(body["metrics"]["runners"], 0);
    assert_eq!(body["metrics"]["queuedJobs"], 0);
    assert_eq!(body["queue"]["missingLabels"], json!([]));
    Ok(())
}

fn iso_millis(millis: i64) -> String {
    chrono::DateTime::from_timestamp_millis(millis)
        .map(|date| date.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
        .unwrap_or_default()
}

fn waiting_alert(body: &Value) -> Option<Value> {
    body["slo"]["alerts"].as_array().and_then(|alerts| {
        alerts
            .iter()
            .find(|alert| alert["title"] == "Jobs have been waiting for over five minutes")
            .cloned()
    })
}

/// #33 and #34: the queue alert names the job it is about and when GitHub
/// last confirmed it, and once attempt 2 of the run starts, the attempt-1 job
/// that was still listed as queued is finished and the alert clears.
#[tokio::test]
async fn a_rerun_clears_the_queue_alert_that_names_its_job() -> Result<()> {
    let fixture = ApiFixture::start().await?;
    let database = fixture.database().await?;
    let queued_at = minutes_ago(30);
    let confirmed_at = minutes_ago(20);
    seed(
        &database,
        &[
            DASHBOARD_REPOSITORIES.to_owned(),
            org_pool("linux", "[\"linux-pool\"]", ""),
            "INSERT INTO workflow_runs (id,repository_id,workflow_name,run_number,run_attempt,event,status,head_sha,html_url,github_created_at,github_updated_at,created_at,updated_at)
               VALUES (100,7,'CI',1,1,'push','in_progress','abc','https://github.com/fixture/app/actions/runs/100',2,2,2,2);".to_owned(),
            format!(
                "INSERT INTO workflow_jobs (id,run_id,name,status,labels,html_url,created_at,updated_at)
                   VALUES (1000,100,'build','queued','[\"self-hosted-linux\"]','https://github.com/fixture/app/actions/runs/100/job/1000',{queued_at},{queued_at});
                 INSERT INTO workflow_job_sync (job_id,run_attempt,confirmed_at) VALUES (1000,1,{confirmed_at});"
            ),
        ],
    )
    .await?;

    let body = overview_of(&fixture).await?;
    let job = json!({
        "id": 1000,
        "name": "build",
        "repository": "fixture/app",
        "workflow": "CI",
        "htmlUrl": "https://github.com/fixture/app/actions/runs/100/job/1000",
        "status": "queued",
        "queuedAt": iso_millis(queued_at),
        "confirmedAt": iso_millis(confirmed_at),
    });
    let alert = waiting_alert(&body).context("the queue alert is up")?;
    assert_eq!(alert["job"], job, "{alert}");
    let detail = alert["detail"].as_str().unwrap_or_default();
    assert!(
        detail.starts_with("30m") && detail.contains("build") && detail.contains("fixture/app"),
        "{detail}"
    );
    assert_eq!(body["slo"]["queue"]["oldestJob"], job);

    // GitHub re-runs the run: attempt 2 is requested.
    let rerun = json!({
        "action": "requested",
        "installation": { "id": 42 },
        "repository": { "id": 7 },
        "workflow_run": {
            "id": 100, "workflow_id": 3, "name": "CI", "run_number": 1, "run_attempt": 2,
            "event": "push", "status": "queued", "conclusion": null, "head_branch": "main",
            "head_sha": "abc", "html_url": "https://github.com/fixture/app/actions/runs/100",
            "created_at": "2026-11-01T14:00:00Z", "updated_at": "2026-11-01T15:00:00Z",
            "run_started_at": "2026-11-01T15:00:00Z",
        },
    })
    .to_string();
    let response = fixture
        .post_webhook_event(
            "delivery-rerun",
            "workflow_run",
            &rerun,
            &ApiFixture::webhook_signature(&rerun)?,
        )
        .await?;
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    assert_eq!(
        ApiFixture::settled_delivery(&database, "delivery-rerun").await?,
        "processed"
    );

    let status = sqlx::query_scalar::<_, String>("SELECT status FROM workflow_jobs WHERE id=1000")
        .fetch_one(&database)
        .await?;
    assert_eq!(status, "completed");
    let body = overview_of(&fixture).await?;
    assert_eq!(waiting_alert(&body), None, "{}", body["slo"]["alerts"]);
    assert_eq!(body["metrics"]["queuedJobs"], 0);
    assert_eq!(body["slo"]["queue"]["oldestSeconds"], Value::Null);
    assert_eq!(body["slo"]["queue"]["oldestJob"], Value::Null);

    // A late event about attempt 1 does not take the run back to it.
    let mut late = serde_json::from_str::<Value>(&rerun)?;
    late["action"] = json!("completed");
    late["workflow_run"]["run_attempt"] = json!(1);
    late["workflow_run"]["status"] = json!("completed");
    late["workflow_run"]["conclusion"] = json!("failure");
    let late = late.to_string();
    let response = fixture
        .post_webhook_event(
            "delivery-late-attempt-1",
            "workflow_run",
            &late,
            &ApiFixture::webhook_signature(&late)?,
        )
        .await?;
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    assert_eq!(
        ApiFixture::settled_delivery(&database, "delivery-late-attempt-1").await?,
        "processed"
    );
    let run = sqlx::query_as::<_, (i64, String)>(
        "SELECT run_attempt,status FROM workflow_runs WHERE id=100",
    )
    .fetch_one(&database)
    .await?;
    assert_eq!((run.0, run.1.as_str()), (2, "queued"));
    Ok(())
}

/// #133: a re-run's job can reach `GridOps` while the run row still reads `completed` from the
/// earlier attempt. The job's own event reopens the run, so the queue and Overview see the
/// job; a late queued event of the finished attempt does not reopen it.
#[tokio::test]
async fn a_rerun_job_arriving_before_its_run_event_reopens_the_completed_run() -> Result<()> {
    let fixture = ApiFixture::start().await?;
    let database = fixture.database().await?;
    seed(
        &database,
        &[
            DASHBOARD_REPOSITORIES.to_owned(),
            org_pool("linux", "[\"linux-pool\"]", ""),
            "INSERT INTO workflow_runs (id,repository_id,workflow_name,run_number,run_attempt,event,status,conclusion,head_sha,html_url,github_created_at,github_updated_at,created_at,updated_at,completed_at)
               VALUES (100,7,'CI',1,1,'push','completed','success','abc','https://github.com/fixture/app/actions/runs/100',2,2,2,2,2);".to_owned(),
        ],
    )
    .await?;

    let job_event = |attempt: i64, job_id: i64| {
        json!({
            "action": "queued",
            "installation": { "id": 42 },
            "repository": { "id": 7 },
            "workflow_job": {
                "id": job_id, "run_id": 100, "run_attempt": attempt, "name": "build",
                "status": "queued", "labels": ["self-hosted-linux"],
                "html_url": format!("https://github.com/fixture/app/actions/runs/100/job/{job_id}"),
            },
        })
        .to_string()
    };

    // A stale queued event of attempt 1 leaves the finished run finished.
    let stale = job_event(1, 1001);
    let response = fixture
        .post_webhook_event(
            "delivery-stale-queued",
            "workflow_job",
            &stale,
            &ApiFixture::webhook_signature(&stale)?,
        )
        .await?;
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    assert_eq!(
        ApiFixture::settled_delivery(&database, "delivery-stale-queued").await?,
        "processed"
    );
    let run = sqlx::query_as::<_, (i64, String)>(
        "SELECT run_attempt,status FROM workflow_runs WHERE id=100",
    )
    .fetch_one(&database)
    .await?;
    assert_eq!((run.0, run.1.as_str()), (1, "completed"));

    // Attempt 2's job arrives first: the run is reopened and its job is counted as queued.
    let rerun = job_event(2, 1002);
    let response = fixture
        .post_webhook_event(
            "delivery-rerun-job",
            "workflow_job",
            &rerun,
            &ApiFixture::webhook_signature(&rerun)?,
        )
        .await?;
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    assert_eq!(
        ApiFixture::settled_delivery(&database, "delivery-rerun-job").await?,
        "processed"
    );
    let run = sqlx::query_as::<_, (i64, String, Option<String>)>(
        "SELECT run_attempt,status,conclusion FROM workflow_runs WHERE id=100",
    )
    .fetch_one(&database)
    .await?;
    assert_eq!((run.0, run.1.as_str(), run.2), (2, "queued", None));
    let body = overview_of(&fixture).await?;
    assert_eq!(body["metrics"]["queuedJobs"], 1, "{}", body["metrics"]);
    Ok(())
}

// ---------------------------------------------------------------------------
// #138: the GitLab platform-connection routes, at the binary level. The
// binary wires the real `GitLabClient`, so these cases are chosen to need no
// answer from GitLab: refusals before any GitLab call, seeded rows, and a
// create against a closed local port, which fails with `Upstream`. The handler behaviour behind a working client is pinned
// by the in-crate tests in `src/resources/gitlab_tests.rs`; a bearer token on
// these routes is checked by `tests/fleet_http/token_access.rs` from the
// documented matrix.
// ---------------------------------------------------------------------------

const GITLAB_CONNECTIONS: &str = "/api/v1/platform-connections/gitlab";
const GITLAB_CONNECTION: &str = "/api/v1/platform-connections/gitlab/{connection_id}";
const GITLAB_VERIFY: &str = "/api/v1/platform-connections/gitlab/{connection_id}/verify";
const GITLAB_ROTATE: &str =
    "/api/v1/platform-connections/gitlab/{connection_id}/webhook-secret/rotate";
const SEEDED_GITLAB_CONNECTION: &str = "d1000000-0000-4000-8000-000000000001";

impl ApiFixture {
    async fn gitlab_request(
        &self,
        method: reqwest::Method,
        template: &str,
        connection_id: &str,
        body: Option<Value>,
        signed_in: bool,
    ) -> Result<(StatusCode, Value)> {
        let url = format!(
            "{}{}",
            self.base_url,
            template.replace("{connection_id}", connection_id)
        );
        let mut request = self
            .client
            .request(method, url)
            .header(header::ORIGIN, &self.base_url);
        if signed_in {
            request = request.header(header::COOKIE, self.session_cookie()?);
        }
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await?;
        let status = response.status();
        let bytes = response.bytes().await?;
        let body = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)
                .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()))
        };
        Ok((status, body))
    }

    async fn make_admin(&self) -> Result<()> {
        sqlx::query("UPDATE users SET role='admin' WHERE id='user-1'")
            .execute(&self.database().await?)
            .await?;
        Ok(())
    }
}

/// Seeds a GitLab connection row (and its two sealed secrets) directly.
async fn seed_gitlab_connection(
    database: &SqlitePool,
    id: &str,
    name: &str,
    base_url: &str,
    scope_kind: &str,
    scope_id: i64,
    scope_path: &str,
) -> Result<()> {
    for key in [
        format!("test.gitlab.{id}.token"),
        format!("test.gitlab.{id}.webhook"),
    ] {
        sqlx::query("INSERT INTO runtime_secrets (key,value,updated_by,updated_at) VALUES (?,'sealed-fixture',NULL,1)")
            .bind(key)
            .execute(database)
            .await?;
    }
    sqlx::query("INSERT INTO gitlab_connections (id,name,base_url,scope_kind,scope_id,scope_path,access_token_key,webhook_secret_key,created_by,created_at,updated_at) VALUES (?,?,?,?,?,?,?,?,NULL,1000,2000)")
        .bind(id)
        .bind(name)
        .bind(base_url)
        .bind(scope_kind)
        .bind(scope_id)
        .bind(scope_path)
        .bind(format!("test.gitlab.{id}.token"))
        .bind(format!("test.gitlab.{id}.webhook"))
        .execute(database)
        .await?;
    Ok(())
}

fn gitlab_create_body(base_url: &str) -> Value {
    json!({
        "name": "Acme app",
        "baseUrl": base_url,
        "scopeKind": "project",
        "scopePath": "acme/app",
        "accessToken": "glpat-binary-level-0123456789",
    })
}

#[tokio::test]
async fn gitlab_connection_routes_are_served_to_admins_only_with_spec_shaped_refusals() -> Result<()>
{
    use reqwest::Method;
    let fixture = ApiFixture::start().await?;
    let id = SEEDED_GITLAB_CONNECTION;
    let operations: [(Method, &str, &str, Option<Value>); 6] = [
        (Method::GET, GITLAB_CONNECTIONS, "get", None),
        (
            Method::POST,
            GITLAB_CONNECTIONS,
            "post",
            Some(gitlab_create_body("https://gitlab.example.com")),
        ),
        (
            Method::PATCH,
            GITLAB_CONNECTION,
            "patch",
            Some(json!({"name": "renamed"})),
        ),
        (Method::DELETE, GITLAB_CONNECTION, "delete", None),
        (Method::POST, GITLAB_VERIFY, "post", None),
        (Method::POST, GITLAB_ROTATE, "post", None),
    ];
    for (method, template, verb, body) in &operations {
        let (status, response) = fixture
            .gitlab_request(method.clone(), template, id, body.clone(), false)
            .await?;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "signed out {verb} {template}: {response}"
        );
        openapi_schema::check_response(template, verb, 401, &response)?;
        // The fixture's user is a member, not a system administrator.
        let (status, response) = fixture
            .gitlab_request(method.clone(), template, id, body.clone(), true)
            .await?;
        if *method == Method::GET {
            assert_eq!(status, StatusCode::OK, "member list: {response}");
            openapi_schema::check_response(template, verb, 200, &response)?;
            assert_eq!(response["canManage"], false);
        } else {
            assert_eq!(
                status,
                StatusCode::FORBIDDEN,
                "member {verb} {template}: {response}"
            );
            openapi_schema::check_response(template, verb, 403, &response)?;
        }
    }
    Ok(())
}

#[tokio::test]
async fn gitlab_connection_list_shows_seeded_connections_and_delete_answers_404_and_409()
-> Result<()> {
    use reqwest::Method;
    let fixture = ApiFixture::start().await?;
    fixture.make_admin().await?;
    let database = fixture.database().await?;
    seed_gitlab_connection(
        &database,
        SEEDED_GITLAB_CONNECTION,
        "Acme app",
        "https://gitlab.example.com",
        "project",
        42,
        "acme/app",
    )
    .await?;
    let group = "d1000000-0000-4000-8000-000000000002";
    seed_gitlab_connection(
        &database,
        group,
        "Acme group",
        "https://gitlab.com",
        "group",
        7,
        "acme",
    )
    .await?;

    let (status, list) = fixture
        .gitlab_request(Method::GET, GITLAB_CONNECTIONS, "", None, true)
        .await?;
    assert_eq!(status, StatusCode::OK, "{list}");
    openapi_schema::check_response(GITLAB_CONNECTIONS, "get", 200, &list)?;
    assert_eq!(list["canManage"], true);
    let items = list["items"].as_array().context("items")?;
    assert_eq!(items.len(), 2, "{list}");
    let project = items
        .iter()
        .find(|item| item["id"] == SEEDED_GITLAB_CONNECTION)
        .context("the project connection")?;
    assert_eq!(
        (
            &project["provider"],
            &project["name"],
            &project["baseUrl"],
            &project["scopeKind"],
            &project["scopeId"],
            &project["scopePath"],
            &project["canManage"]
        ),
        (
            &json!("gitlab"),
            &json!("Acme app"),
            &json!("https://gitlab.example.com"),
            &json!("project"),
            &json!(42),
            &json!("acme/app"),
            &json!(true)
        ),
    );
    for (field, millis) in [("createdAt", 1000), ("updatedAt", 2000)] {
        let stamp = project[field].as_str().context(field)?;
        assert_eq!(
            chrono::DateTime::parse_from_rfc3339(stamp)?.timestamp_millis(),
            millis,
            "{field}"
        );
    }

    let (status, body) = fixture
        .gitlab_request(
            Method::DELETE,
            GITLAB_CONNECTION,
            "d1000000-0000-4000-8000-0000000000ff",
            None,
            true,
        )
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    openapi_schema::check_response(GITLAB_CONNECTION, "delete", 404, &body)?;

    seed(&database, &[
        org_pool("gitlab-target-pool", "[]", ""),
        format!("INSERT INTO runner_pool_gitlab_connections (pool_id,connection_id,created_at) VALUES ('gitlab-target-pool','{group}',1);"),
    ]).await?;
    let (status, body) = fixture
        .gitlab_request(Method::DELETE, GITLAB_CONNECTION, group, None, true)
        .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    openapi_schema::check_response(GITLAB_CONNECTION, "delete", 409, &body)?;

    // #183: opening the fleet's target list gives every GitLab connection a
    // fleet target. A connection that nothing else ever used still removes.
    let (status, targets) = fixture
        .gitlab_request(Method::GET, FLEET_TARGETS, "", None, true)
        .await?;
    assert_eq!(status, StatusCode::OK, "{targets}");
    let listed_target = gitlab_target(&database, SEEDED_GITLAB_CONNECTION).await?;
    assert!(listed(&targets, &listed_target), "{targets}");
    let (status, body) = fixture
        .gitlab_request(
            Method::DELETE,
            GITLAB_CONNECTION,
            SEEDED_GITLAB_CONNECTION,
            None,
            true,
        )
        .await?;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    openapi_schema::check_response(GITLAB_CONNECTION, "delete", 204, &body)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// #183: removing a GitLab connection retires its fleet targets
// ---------------------------------------------------------------------------

const FLEET_TARGETS: &str = "/api/v1/fleet/targets";
const OTHER_GITLAB_CONNECTION: &str = "d1000000-0000-4000-8000-000000000002";
const FLEET_MACHINE: &str = "c1830000-0000-4000-8000-000000000001";
const FLEET_MACHINE_DOMAIN: &str = "c1830000-0000-4000-8000-000000000002";
const FLEET_MACHINE_BACKEND: &str = "c1830000-0000-4000-8000-000000000003";

/// A `fleet.target.retired` event: target, host, placement, actor, detail.
type RetiredEvent = (
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    String,
);

/// Whether a `GET /api/v1/fleet/targets` body offers `target`.
fn listed(body: &Value, target: &str) -> bool {
    body["items"]
        .as_array()
        .is_some_and(|items| items.iter().any(|item| item["id"] == target))
}

/// The fleet target of GitLab connection `connection`.
async fn gitlab_target(database: &SqlitePool, connection: &str) -> Result<String> {
    sqlx::query_scalar("SELECT id FROM fleet_ci_targets WHERE gitlab_connection_id=?")
        .bind(connection)
        .fetch_optional(database)
        .await?
        .with_context(|| format!("{connection} has a fleet target"))
}

/// The two GitLab connections of these tests: a project one ("Acme app") and
/// a group one ("Acme group").
async fn seed_two_gitlab_connections(database: &SqlitePool) -> Result<()> {
    seed_gitlab_connection(
        database,
        SEEDED_GITLAB_CONNECTION,
        "Acme app",
        "https://gitlab.example.com",
        "project",
        42,
        "acme/app",
    )
    .await?;
    seed_gitlab_connection(
        database,
        OTHER_GITLAB_CONNECTION,
        "Acme group",
        "https://gitlab.example.com",
        "group",
        7,
        "acme",
    )
    .await
}

/// An approved fleet machine ("host-c") with one Linux Docker backend.
async fn seed_fleet_machine(database: &SqlitePool) -> Result<()> {
    seed(database, &[format!(
        "INSERT INTO fleet_hosts (id,name,host_os,architecture,enrollment_state,lifecycle_state,integrity_state,created_at,updated_at)
           VALUES ('{FLEET_MACHINE}','host-c','linux','x64','approved','active','verified',1,1);
         INSERT INTO host_resource_domains (id,host_id,parent_domain_id,name,cpu_millis,memory_mib,disk_bytes)
           VALUES ('{FLEET_MACHINE_DOMAIN}','{FLEET_MACHINE}',NULL,'Physical',4000,8192,107374182400);
         INSERT INTO host_backends (id,host_id,domain_id,runtime_kind,execution_os,architecture,readiness,enabled,created_at,updated_at)
           VALUES ('{FLEET_MACHINE_BACKEND}','{FLEET_MACHINE}','{FLEET_MACHINE_DOMAIN}','docker','linux','x64','ready',1,1,1);"
    )]).await
}

/// A GitLab pool of installation 42 that uses `connections`.
fn gitlab_pool_rows(pool_id: &str, connections: &[&str]) -> Vec<String> {
    let mut rows = vec![format!(
        "INSERT INTO runner_pools (id,installation_id,name,scope,provider,providers,labels,image,docker_image,tart_image,created_at,updated_at)
           VALUES ('{pool_id}',42,'{pool_id}','gitlab','docker','[\"docker\"]','[\"docker\"]','registry.example.test/gitlab-runner:v17','registry.example.test/gitlab-runner:v17','',1,1);"
    )];
    for connection in connections {
        rows.push(format!(
            "INSERT INTO runner_pool_gitlab_connections (pool_id,connection_id,created_at) VALUES ('{pool_id}','{connection}',1);"
        ));
    }
    rows
}

/// A GitLab pool on fleet machines: the pool, its connection, and its fleet
/// settings saved (one Linux Docker platform), which links the connection's
/// target to the platform. Returns the platform's profile id.
async fn gitlab_fleet_pool(
    database: &SqlitePool,
    pool_id: &str,
    connection: &str,
) -> Result<String> {
    seed(database, &gitlab_pool_rows(pool_id, &[connection])).await?;
    let settings: gridops_core::fleet::targets::FleetSettingsInput =
        serde_json::from_value(json!({
            "enabled": true,
            "mode": "ephemeral",
            "cpuMillis": 1000,
            "memoryMib": 1024,
            "diskBytes": 0,
            "platforms": [{
                "runtimeKind": "docker",
                "executionOs": "linux",
                "architecture": "x64",
                "image": "registry.example.test/gitlab-runner:v17",
            }],
        }))?;
    gridops_core::fleet::targets::save_pool_fleet(database, pool_id, &settings).await?;
    Ok(sqlx::query_scalar(
        "SELECT id FROM pool_execution_profiles WHERE pool_id=? AND archived_at IS NULL",
    )
    .bind(pool_id)
    .fetch_one(database)
    .await?)
}

/// What the pool update does to a pool's GitLab connections: it replaces
/// them (`update_runner_pool`, resources.rs), leaving the platform's links
/// to the old targets as they were.
async fn switch_gitlab_connection(
    database: &SqlitePool,
    pool_id: &str,
    connection: &str,
) -> Result<()> {
    seed(database, &[format!(
        "DELETE FROM runner_pool_gitlab_connections WHERE pool_id='{pool_id}';
         INSERT INTO runner_pool_gitlab_connections (pool_id,connection_id,created_at) VALUES ('{pool_id}','{connection}',3);"
    )]).await
}

/// A CI workload of `pool` on `target`: its operation and intent (`status`),
/// and when `placement` names a state, its placement on the fleet machine.
/// Returns (intent id, placement id).
async fn fleet_workload(
    database: &SqlitePool,
    pool: &str,
    profile: &str,
    target: &str,
    status: &str,
    placement: Option<&str>,
) -> Result<(String, String)> {
    let intent = Uuid::new_v4().to_string();
    let placement_id = Uuid::new_v4().to_string();
    let mut rows = vec![format!(
        "INSERT INTO fleet_operations (id,kind,principal_kind,principal_scope,idempotency_key,request_hash,status,created_at,updated_at)
           VALUES ('{intent}','submit_workload','autoscaler','{pool}','{intent}','hash','succeeded',1,1);
         INSERT INTO workload_intents (id,workload_id,generation,kind,pool_id,profile_id,target_id,expected_profile_revision,status,created_at,updated_at)
           VALUES ('{intent}','{intent}',1,'ci_runner','{pool}','{profile}','{target}',1,'{status}',1,1);"
    )];
    if let Some(state) = placement {
        rows.push(format!(
            "INSERT INTO workload_placements (id,intent_id,workload_id,generation,host_id,backend_id,host_epoch,profile_revision,target_id,config_snapshot_json,cpu_millis,memory_mib,disk_bytes,state,created_at,updated_at)
               VALUES ('{placement_id}','{intent}','{intent}',1,'{FLEET_MACHINE}','{FLEET_MACHINE_BACKEND}',1,1,'{target}','{{}}',1000,1024,0,'{state}',1,1);"
        ));
    }
    seed(database, &rows).await?;
    Ok((intent, placement_id))
}

/// Everything removing a connection may change: the connections, each
/// target's connection, the machine grants, the platform links, the
/// retirement events, the removal audit events and the stored secrets.
async fn removal_state(database: &SqlitePool) -> Result<String> {
    Ok(sqlx::query_scalar(
        "SELECT json_object(
           'connections',(SELECT json_group_array(id) FROM (SELECT id FROM gitlab_connections ORDER BY id)),
           'targets',(SELECT json_group_array(json_array(id,gitlab_connection_id)) FROM (SELECT * FROM fleet_ci_targets ORDER BY id)),
           'grants',(SELECT json_group_array(json_array(host_id,target_id,revision,revoked_at)) FROM (SELECT * FROM host_target_grants ORDER BY host_id,target_id)),
           'links',(SELECT json_group_array(json_array(profile_id,target_id,enabled,revoked_at)) FROM (SELECT * FROM profile_ci_targets ORDER BY profile_id,target_id)),
           'retiredEvents',(SELECT COUNT(*) FROM fleet_events WHERE kind='fleet.target.retired'),
           'removals',(SELECT COUNT(*) FROM audit_events WHERE action='gitlab.connection_deleted'),
           'secrets',(SELECT json_group_array(key) FROM (SELECT key FROM runtime_secrets ORDER BY key)))",
    )
    .fetch_one(database)
    .await?)
}

/// The metadata of the `gitlab.connection_deleted` audit event of `connection`.
async fn removal_audit(database: &SqlitePool, connection: &str) -> Result<Value> {
    let metadata: String = sqlx::query_scalar(
        "SELECT metadata FROM audit_events WHERE action='gitlab.connection_deleted' AND target_id=?",
    )
    .bind(connection)
    .fetch_one(database)
    .await?;
    Ok(serde_json::from_str(&metadata)?)
}

/// #183 (a), the issue's case as found on prod: a GitLab connection whose
/// pool ran on fleet machines and was then deleted, so all that is left is
/// one machine's grant on the connection's target (schedule, native and
/// Docker socket all off). Removing the connection answers 204 instead of a
/// 409. The target row stays, retired and without a connection; the grant is
/// revoked with its revision bumped; one `fleet.target.retired` event (no
/// host, the deleting user as actor) and the audit event record it. The
/// retired target is no longer offered for granting machines, and a grant on
/// it is a 404 that changes nothing.
#[tokio::test]
async fn removing_a_gitlab_connection_retires_its_fleet_target_and_revokes_its_grant() -> Result<()>
{
    use reqwest::Method;
    let fixture = ApiFixture::start().await?;
    fixture.make_admin().await?;
    let database = fixture.database().await?;
    seed_gitlab_connection(
        &database,
        SEEDED_GITLAB_CONNECTION,
        "gridops-e2e (prod check)",
        "https://gitlab.example.com",
        "project",
        42,
        "acme/app",
    )
    .await?;
    seed_fleet_machine(&database).await?;
    gitlab_fleet_pool(&database, "gl-prod", SEEDED_GITLAB_CONNECTION).await?;
    let target = gitlab_target(&database, SEEDED_GITLAB_CONNECTION).await?;
    let (status, targets) = fixture
        .gitlab_request(Method::GET, FLEET_TARGETS, "", None, true)
        .await?;
    assert_eq!(status, StatusCode::OK, "{targets}");
    assert!(listed(&targets, &target), "offered before: {targets}");
    let grant = format!("/api/v1/fleet/hosts/{FLEET_MACHINE}/grants/{target}");
    let all_off = json!({"allowSchedule": false, "allowNative": false, "allowDockerSocket": false});
    let (status, body) = fixture
        .gitlab_request(Method::POST, &grant, "", Some(all_off.clone()), true)
        .await?;
    assert_eq!(status, StatusCode::OK, "granting the live target: {body}");
    assert!(
        gridops_core::fleet::targets::delete_pool(&database, "gl-prod").await?,
        "the pool deletes"
    );

    let (status, body) = fixture
        .gitlab_request(
            Method::DELETE,
            GITLAB_CONNECTION,
            SEEDED_GITLAB_CONNECTION,
            None,
            true,
        )
        .await?;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    openapi_schema::check_response(GITLAB_CONNECTION, "delete", 204, &body)?;

    let row: (String, Option<String>, bool) = sqlx::query_as(
        "SELECT kind,gitlab_connection_id,retired_at IS NOT NULL FROM fleet_ci_targets WHERE id=?",
    )
    .bind(&target)
    .fetch_one(&database)
    .await?;
    assert_eq!(row, ("gitlab_project".to_owned(), None, true), "retired");
    let grant_row = || {
        sqlx::query_as::<_, (i64, bool)>(
            "SELECT revision,revoked_at IS NOT NULL FROM host_target_grants WHERE host_id=? AND target_id=?",
        )
        .bind(FLEET_MACHINE)
        .bind(target.clone())
    };
    assert_eq!(
        grant_row().fetch_one(&database).await?,
        (2, true),
        "grant revoked"
    );
    let events: Vec<RetiredEvent> = sqlx::query_as(
        "SELECT target_id,host_id,placement_id,actor_user_id,detail_json FROM fleet_events WHERE kind='fleet.target.retired'",
    )
    .fetch_all(&database)
    .await?;
    let [(event_target, host, placement, actor, detail)] = events.as_slice() else {
        anyhow::bail!("one fleet.target.retired event: {events:?}");
    };
    assert_eq!(
        (event_target, host, placement, actor.as_deref()),
        (&target, &None, &None, Some("user-1")),
    );
    assert!(detail.contains(SEEDED_GITLAB_CONNECTION), "{detail}");
    let audit = removal_audit(&database, SEEDED_GITLAB_CONNECTION).await?;
    assert_eq!(
        (
            &audit["retiredTargetIds"],
            &audit["hostGrantsRevoked"],
            &audit["sessionGrantsRevoked"],
            &audit["profileLinksRevoked"],
        ),
        (&json!([target]), &json!(1), &json!(0), &json!(0)),
        "{audit}"
    );
    let left: (i64, i64) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM gitlab_connections WHERE id=?1),(SELECT COUNT(*) FROM runtime_secrets WHERE key LIKE 'test.gitlab.' || ?1 || '.%')",
    )
    .bind(SEEDED_GITLAB_CONNECTION)
    .fetch_one(&database)
    .await?;
    assert_eq!(left, (0, 0), "the connection and its secrets are gone");

    let (status, targets) = fixture
        .gitlab_request(Method::GET, FLEET_TARGETS, "", None, true)
        .await?;
    assert_eq!(status, StatusCode::OK, "{targets}");
    assert!(!listed(&targets, &target), "not offered after: {targets}");
    let (status, body) = fixture
        .gitlab_request(Method::POST, &grant, "", Some(all_off), true)
        .await?;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "granting a retired target: {body}"
    );
    assert_eq!(body["code"], "not_found", "{body}");
    assert_eq!(
        grant_row().fetch_one(&database).await?,
        (2, true),
        "the refused grant changed nothing"
    );
    Ok(())
}

/// #183 (b), the history case: a GitLab pool ran a workload on a fleet
/// machine (its intent admitted, its placement cleaned, a fleet event
/// written), then moved to another connection through the pool update, which
/// leaves its platform's link to the old target enabled. Removing the old
/// connection answers 204: the intent, the placement and the event still name
/// the target, now retired; the platform link and the machine grant are
/// revoked. The other connection's target is untouched.
#[tokio::test]
async fn removing_a_gitlab_connection_keeps_its_fleet_history_and_revokes_its_platform_link()
-> Result<()> {
    use reqwest::Method;
    let fixture = ApiFixture::start().await?;
    fixture.make_admin().await?;
    let database = fixture.database().await?;
    seed_two_gitlab_connections(&database).await?;
    seed_fleet_machine(&database).await?;
    let profile = gitlab_fleet_pool(&database, "gl-history", SEEDED_GITLAB_CONNECTION).await?;
    let target = gitlab_target(&database, SEEDED_GITLAB_CONNECTION).await?;
    let other_target = gitlab_target(&database, OTHER_GITLAB_CONNECTION).await?;
    let (intent, placement) = fleet_workload(
        &database,
        "gl-history",
        &profile,
        &target,
        "admitted",
        Some("cleaned"),
    )
    .await?;
    seed(&database, &[format!(
        "INSERT INTO host_target_grants (host_id,target_id,allow_schedule,granted_by) VALUES ('{FLEET_MACHINE}','{target}',1,'user-1');
         INSERT INTO fleet_events (id,host_id,placement_id,target_id,kind,created_at) VALUES ('{}','{FLEET_MACHINE}','{placement}','{target}','placement.cleaned',2);",
        Uuid::new_v4()
    )]).await?;
    switch_gitlab_connection(&database, "gl-history", OTHER_GITLAB_CONNECTION).await?;

    let (status, body) = fixture
        .gitlab_request(
            Method::DELETE,
            GITLAB_CONNECTION,
            SEEDED_GITLAB_CONNECTION,
            None,
            true,
        )
        .await?;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    openapi_schema::check_response(GITLAB_CONNECTION, "delete", 204, &body)?;

    let history: (String, String, i64) = sqlx::query_as(
        "SELECT (SELECT target_id FROM workload_intents WHERE id=?1),
                (SELECT target_id FROM workload_placements WHERE id=?2),
                (SELECT COUNT(*) FROM fleet_events WHERE placement_id=?2 AND target_id=?3)",
    )
    .bind(&intent)
    .bind(&placement)
    .bind(&target)
    .fetch_one(&database)
    .await?;
    assert_eq!(history, (target.clone(), target.clone(), 1), "history kept");
    let retired: (Option<String>, bool) = sqlx::query_as(
        "SELECT gitlab_connection_id,retired_at IS NOT NULL FROM fleet_ci_targets WHERE id=?",
    )
    .bind(&target)
    .fetch_one(&database)
    .await?;
    assert_eq!(retired, (None, true), "the target is retired");
    let link: (i64, bool) = sqlx::query_as(
        "SELECT enabled,revoked_at IS NOT NULL FROM profile_ci_targets WHERE profile_id=? AND target_id=?",
    )
    .bind(&profile)
    .bind(&target)
    .fetch_one(&database)
    .await?;
    assert_eq!(link, (0, true), "the platform link is revoked");
    let grant: (i64, bool) = sqlx::query_as(
        "SELECT revision,revoked_at IS NOT NULL FROM host_target_grants WHERE host_id=? AND target_id=?",
    )
    .bind(FLEET_MACHINE)
    .bind(&target)
    .fetch_one(&database)
    .await?;
    assert_eq!(grant, (2, true), "the machine grant is revoked");
    let untouched: (Option<String>, bool) = sqlx::query_as(
        "SELECT gitlab_connection_id,retired_at IS NOT NULL FROM fleet_ci_targets WHERE id=?",
    )
    .bind(&other_target)
    .fetch_one(&database)
    .await?;
    assert_eq!(
        untouched,
        (Some(OTHER_GITLAB_CONNECTION.to_owned()), false),
        "the other connection's target"
    );
    let audit = removal_audit(&database, SEEDED_GITLAB_CONNECTION).await?;
    assert_eq!(
        (
            &audit["retiredTargetIds"],
            &audit["hostGrantsRevoked"],
            &audit["profileLinksRevoked"],
        ),
        (&json!([target]), &json!(1), &json!(1)),
        "{audit}"
    );
    Ok(())
}

/// Removes `connection` expecting a 409 that leaves everything as `before`;
/// returns the error message.
async fn refused_removal(
    fixture: &ApiFixture,
    database: &SqlitePool,
    connection: &str,
    before: &str,
) -> Result<String> {
    let (status, body) = fixture
        .gitlab_request(
            reqwest::Method::DELETE,
            GITLAB_CONNECTION,
            connection,
            None,
            true,
        )
        .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    openapi_schema::check_response(GITLAB_CONNECTION, "delete", 409, &body)?;
    assert_eq!(
        removal_state(database).await?,
        before,
        "a refused removal changes nothing: {body}"
    );
    Ok(body["error"].as_str().context("error message")?.to_owned())
}

/// #183 item 2: removing a GitLab connection is refused, changing nothing,
/// while anything may still run through it, and each 409 says what to clear.
/// In order: a pool that uses it and a live runner registered through it (both
/// as before #183), then work of another pool on its fleet target: a queued
/// intent, a placement still running, and a cleaned placement whose capacity
/// is not released yet, each named by its pool. Once the capacity is
/// released, the admitted intent left behind is history and the connection
/// removes.
#[tokio::test]
async fn a_gitlab_connection_is_not_removed_while_anything_still_runs_through_it() -> Result<()> {
    use reqwest::Method;
    let fixture = ApiFixture::start().await?;
    fixture.make_admin().await?;
    let database = fixture.database().await?;
    seed_two_gitlab_connections(&database).await?;
    seed_fleet_machine(&database).await?;
    let profile = gitlab_fleet_pool(&database, "gl-live", SEEDED_GITLAB_CONNECTION).await?;
    let target = gitlab_target(&database, SEEDED_GITLAB_CONNECTION).await?;
    switch_gitlab_connection(&database, "gl-live", OTHER_GITLAB_CONNECTION).await?;
    let mut rows = gitlab_pool_rows("gl-member", &[SEEDED_GITLAB_CONNECTION]);
    rows.push(format!(
        "INSERT INTO runners (id,pool_id,name,ci_platform,gitlab_connection_id,gitlab_runner_id,status,created_at,updated_at)
           VALUES ('gl-runner','gl-member','gl-runner','gitlab','{SEEDED_GITLAB_CONNECTION}',77,'online',1,1);
         INSERT INTO host_target_grants (host_id,target_id,allow_schedule,granted_by) VALUES ('{FLEET_MACHINE}','{target}',1,'user-1');"
    ));
    seed(&database, &rows).await?;
    let (queued, _) =
        fleet_workload(&database, "gl-live", &profile, &target, "queued", None).await?;
    let before = removal_state(&database).await?;

    let message = refused_removal(&fixture, &database, SEEDED_GITLAB_CONNECTION, &before).await?;
    assert!(
        message.contains("gl-member"),
        "the pool comes first: {message}"
    );

    seed(
        &database,
        &["DELETE FROM runner_pool_gitlab_connections WHERE pool_id='gl-member';".to_owned()],
    )
    .await?;
    let message = refused_removal(&fixture, &database, SEEDED_GITLAB_CONNECTION, &before).await?;
    assert!(
        message.contains("1 runner registered through Acme app"),
        "then the live runner: {message}"
    );

    seed(
        &database,
        &["UPDATE runners SET deleted_at=5 WHERE id='gl-runner';".to_owned()],
    )
    .await?;
    let message = refused_removal(&fixture, &database, SEEDED_GITLAB_CONNECTION, &before).await?;
    assert!(message.contains("gl-live"), "a queued intent: {message}");

    seed(
        &database,
        &[format!(
            "UPDATE workload_intents SET status='cancelled' WHERE id='{queued}';"
        )],
    )
    .await?;
    let (_, placement) = fleet_workload(
        &database,
        "gl-live",
        &profile,
        &target,
        "admitted",
        Some("running"),
    )
    .await?;
    let allocation = Uuid::new_v4();
    seed(&database, &[format!(
        "INSERT INTO capacity_allocations (id,placement_id,host_id,backend_id,host_epoch,domain_id,policy_revision,cpu_millis,memory_mib,disk_bytes,state,created_at,updated_at)
           VALUES ('{allocation}','{placement}','{FLEET_MACHINE}','{FLEET_MACHINE_BACKEND}',1,'{FLEET_MACHINE_DOMAIN}',1,1000,1024,0,'committed',1,1);"
    )]).await?;
    let message = refused_removal(&fixture, &database, SEEDED_GITLAB_CONNECTION, &before).await?;
    assert!(
        message.contains("gl-live"),
        "a running placement: {message}"
    );

    seed(
        &database,
        &[format!(
            "UPDATE workload_placements SET state='cleaned' WHERE id='{placement}';"
        )],
    )
    .await?;
    let message = refused_removal(&fixture, &database, SEEDED_GITLAB_CONNECTION, &before).await?;
    assert!(
        message.contains("gl-live"),
        "capacity still charged: {message}"
    );

    seed(&database, &[format!(
        "UPDATE workload_placements SET local_absence_proven_at=6,delayed_starts_excluded_at=6 WHERE id='{placement}';
         UPDATE capacity_allocations SET state='released',released_at=6 WHERE id='{allocation}';"
    )]).await?;
    let (status, body) = fixture
        .gitlab_request(
            Method::DELETE,
            GITLAB_CONNECTION,
            SEEDED_GITLAB_CONNECTION,
            None,
            true,
        )
        .await?;
    assert_eq!(status, StatusCode::NO_CONTENT, "once drained: {body}");
    Ok(())
}

#[tokio::test]
async fn an_unreachable_gitlab_makes_a_create_a_400_and_invalid_input_never_gets_that_far()
-> Result<()> {
    use reqwest::Method;
    let fixture = ApiFixture::start().await?;
    fixture.make_admin().await?;
    // Port 1 on loopback refuses the connection: no request leaves the host.
    let (status, body) = fixture
        .gitlab_request(
            Method::POST,
            GITLAB_CONNECTIONS,
            "",
            Some(gitlab_create_body("http://127.0.0.1:1")),
            true,
        )
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    openapi_schema::check_response(GITLAB_CONNECTIONS, "post", 400, &body)?;
    assert_eq!(body["error"], "GitLab request failed", "{body}");
    let (status, body) = fixture
        .gitlab_request(
            Method::POST,
            GITLAB_CONNECTIONS,
            "",
            Some(gitlab_create_body("ftp://gitlab.example.com")),
            true,
        )
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    openapi_schema::check_response(GITLAB_CONNECTIONS, "post", 400, &body)?;
    assert_ne!(
        body["error"], "GitLab request failed",
        "refused before GitLab: {body}"
    );
    let database = fixture.database().await?;
    let stored: (i64, i64) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM gitlab_connections),(SELECT COUNT(*) FROM runtime_secrets WHERE key LIKE '%gitlab%')",
    )
    .fetch_one(&database)
    .await?;
    assert_eq!(stored, (0, 0), "nothing is stored");
    Ok(())
}

#[tokio::test]
async fn a_cors_preflight_from_the_app_allows_patch() -> Result<()> {
    let fixture = ApiFixture::start().await?;
    let response = fixture
        .client
        .request(
            reqwest::Method::OPTIONS,
            format!(
                "{}/api/v1/platform-connections/gitlab/{SEEDED_GITLAB_CONNECTION}",
                fixture.base_url
            ),
        )
        .header(header::ORIGIN, &fixture.base_url)
        .header("access-control-request-method", "PATCH")
        .header("access-control-request-headers", "content-type")
        .send()
        .await?;
    let allowed = response
        .headers()
        .get("access-control-allow-methods")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    assert!(
        allowed.split(',').any(|method| method.trim() == "PATCH"),
        "access-control-allow-methods: {allowed:?}"
    );
    Ok(())
}
