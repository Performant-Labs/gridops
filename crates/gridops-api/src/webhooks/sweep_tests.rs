//! #342: GitHub webhooks are acknowledged first and processed off the request
//! path, and a periodic sweep re-processes the deliveries left behind.
//!
//! - `receive` checks the signature, records the delivery as `received` with
//!   its payload, and answers 202 without waiting for processing.
//! - One background task owns automatic processing (A ruling 3): it takes the
//!   ids `receive` hands it, and runs the sweep on an interval.
//!   `AppState::start_webhook_processor` starts it; `main` calls it at
//!   startup, as it starts the speed refresher, so in these tests nothing is
//!   processed in the background unless a test starts it.
//! - One sweep pass, `sweep::run_pass`, re-processes the signed deliveries
//!   still `received` past a short grace, and the `failed` ones whose next
//!   attempt is due, oldest first. Each failure counts an attempt in
//!   `attempts` and sets `next_attempt_at` by a backoff; after the last
//!   attempt the delivery stays `failed` with its error and payload. Each pass
//!   records itself in the `lastWebhookSweepAt` setting (A ruling 7).
//!
//! Every test builds its own migrated temporary database and an `AppState`
//! over it, and drives `receive` through the real public routes.
//! Processing is made to fail by a test trigger that refuses inserts into
//! `installations`, the table an `installation` event writes.

use std::time::Duration;

use anyhow::{Context as _, Result, anyhow};
use axum::{
    Router,
    body::Body,
    http::{Method, Request, StatusCode, header},
};
use gridops_core::{BitbucketClient, Config, GitHubClient, Vault, now_millis};
use hmac::{Hmac, Mac as _};
use serde_json::{Value, json};
use sha2::Sha256;
use sqlx::SqlitePool;
use tower::ServiceExt as _;

use super::sweep;
use crate::state::{AppState, GITHUB_WEBHOOK_SECRET};

const PUBLIC: &str = "https://gridops.example";
const WEBHOOK: &str = "/api/v1/webhooks/github";
const SECRET: &str = "sweep-test-webhook-secret";
const HOUR: i64 = 3_600_000;

/// Refuses every insert into `installations`, so processing an
/// `installation` event fails; `MEND` drops it.
const BREAK: &str = "CREATE TRIGGER sweep_test_refuses_installations
                     BEFORE INSERT ON installations
                     BEGIN SELECT RAISE(ABORT, 'installations refused by the test'); END;";
const MEND: &str = "DROP TRIGGER sweep_test_refuses_installations;";

struct Harness {
    state: AppState,
    router: Router,
    database: SqlitePool,
    vault: Vault,
    /// Holds the database; removed with everything in it on drop.
    _directory: tempfile::TempDir,
}

/// A delivery row as the tests read it back.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
struct Delivery {
    status: String,
    error: Option<String>,
    has_payload: bool,
    attempts: i64,
    next_attempt_at: Option<i64>,
}

async fn harness() -> Result<Harness> {
    let path_temp = tempfile::Builder::new()
        .prefix("gridops-webhook-sweep-")
        .tempdir()?;
    let path = path_temp.path().join("db.sqlite");
    let database = gridops_core::connect_database_path(&path).await?;
    // The manager is unreachable: a test that reaches it fails fast.
    let config = Config::from_env()?
        .with_base_url(url::Url::parse(PUBLIC)?)
        .with_manager(
            url::Url::parse("http://127.0.0.1:9")?,
            "test-manager-credential",
        );
    let vault = Vault::new([7_u8; 32], b"webhook-sweep-test-session".to_vec());
    sqlx::query(
        "INSERT INTO runtime_secrets (key,value,updated_by,updated_at) VALUES (?,?,NULL,1)",
    )
    .bind(GITHUB_WEBHOOK_SECRET)
    .bind(vault.seal(SECRET)?)
    .execute(&database)
    .await?;
    let github = GitHubClient::new(config.clone())?;
    let bitbucket = BitbucketClient::new()?;
    let state = AppState::new(config, database.clone(), vault.clone(), github, bitbucket)?;
    let router = crate::public_routes()
        .merge(crate::session_routes())
        .with_state(state.clone());
    Ok(Harness {
        state,
        router,
        database,
        vault,
        _directory: path_temp,
    })
}

/// An `installation` event: processing it records installation `id` with
/// account `login`.
fn installation_event(id: i64, login: &str) -> Value {
    json!({
        "action": "created",
        "installation": {
            "id": id,
            "account": { "id": id, "login": login, "type": "Organization" },
            "target_type": "Organization",
            "repository_selection": "selected",
        },
    })
}

fn signature(body: &[u8]) -> Result<String> {
    let mut mac = Hmac::<Sha256>::new_from_slice(SECRET.as_bytes())?;
    mac.update(body);
    Ok(format!(
        "sha256={}",
        hex::encode(mac.finalize().into_bytes())
    ))
}

impl Harness {
    /// Posts `payload` as GitHub delivery `id` of `event`, correctly signed.
    async fn post(&self, id: &str, event: &str, payload: &Value) -> Result<(StatusCode, Value)> {
        let body = payload.to_string().into_bytes();
        let request = Request::builder()
            .method(Method::POST)
            .uri(WEBHOOK)
            .header(header::CONTENT_TYPE, "application/json")
            .header("x-github-delivery", id)
            .header("x-github-event", event)
            .header("x-hub-signature-256", signature(&body)?)
            .body(Body::from(body))?;
        self.respond(request).await
    }

    async fn respond(&self, request: Request<Body>) -> Result<(StatusCode, Value)> {
        let response = self.router.clone().oneshot(request).await?;
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024).await?;
        let body = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)
                .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()))
        };
        Ok((status, body))
    }

    /// Records delivery `id` as a stopped API would have left it: `status`,
    /// signed or not, received at `received_at`, carrying `payload` as an
    /// `installation` event.
    async fn stored(
        &self,
        id: &str,
        status: &str,
        signature_valid: bool,
        received_at: i64,
        payload: &Value,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO webhook_deliveries (id,event,action,signature_valid,status,payload,received_at)
             VALUES (?,'installation','created',?,?,?,?)",
        )
        .bind(id)
        .bind(signature_valid)
        .bind(status)
        .bind(payload.to_string())
        .bind(received_at)
        .execute(&self.database)
        .await?;
        Ok(())
    }

    /// Makes delivery `id`'s next attempt due now.
    async fn due(&self, id: &str) -> Result<()> {
        self.next_attempt(id, now_millis() - 1).await
    }

    async fn next_attempt(&self, id: &str, at: i64) -> Result<()> {
        sqlx::query("UPDATE webhook_deliveries SET next_attempt_at=? WHERE id=?")
            .bind(at)
            .bind(id)
            .execute(&self.database)
            .await?;
        Ok(())
    }

    /// One sweep pass, whatever it reports.
    async fn sweep(&self) -> Result<()> {
        if let Err(error) = sweep::run_pass(&self.state).await {
            return Err(anyhow!("the sweep pass failed: {error:?}"));
        }
        Ok(())
    }

    async fn delivery(&self, id: &str) -> Result<Delivery> {
        sqlx::query_as::<_, Delivery>(
            "SELECT status,error,payload IS NOT NULL AS has_payload,attempts,next_attempt_at
               FROM webhook_deliveries WHERE id=?",
        )
        .bind(id)
        .fetch_optional(&self.database)
        .await?
        .with_context(|| format!("delivery {id} is recorded"))
    }

    async fn status(&self, id: &str) -> Result<String> {
        Ok(self.delivery(id).await?.status)
    }

    /// The account login of installation `id`, if processing recorded it.
    async fn installation(&self, id: i64) -> Result<Option<String>> {
        Ok(
            sqlx::query_scalar("SELECT account_login FROM installations WHERE id=?")
                .bind(id)
                .fetch_optional(&self.database)
                .await?,
        )
    }

    /// Waits up to ten seconds for delivery `id` to leave `received`.
    async fn settled(&self, id: &str) -> Result<String> {
        for _ in 0..500 {
            let status = self.status(id).await?;
            if status != "received" {
                return Ok(status);
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        self.status(id).await
    }

    /// Seeds a system administrator with a session; returns the cookie.
    async fn sign_in_admin(&self) -> Result<String> {
        let now = now_millis();
        sqlx::query("INSERT INTO users (id,github_id,login,role,access_token,last_login_at,created_at,updated_at) VALUES ('admin-1',1,'admin-1','admin','',?,?,?)")
            .bind(now).bind(now).bind(now)
            .execute(&self.database).await?;
        let token = "session-admin-1".to_owned();
        sqlx::query("INSERT INTO sessions (id,token_hash,user_id,expires_at,last_seen_at,created_at) VALUES ('session-row-admin-1',?,'admin-1',?,?,?)")
            .bind(gridops_core::crypto::hash_token(&token))
            .bind(now + 3_600_000)
            .bind(now)
            .bind(now)
            .execute(&self.database)
            .await?;
        Ok(format!(
            "gridops_session={token}.{}",
            self.vault.sign(&token)?
        ))
    }
}

// ---------------------------------------------------------------------------
// Acknowledge first
// ---------------------------------------------------------------------------

/// Brief req 1: the handler records the delivery as `received`, with its
/// payload, and answers 202 without processing it. Processing that would
/// fail neither fails nor changes the response: no background task runs here,
/// so the delivery is still `received` and nothing it would write exists.
/// (Today the handler processes inside the request: the delivery is already
/// `failed` when the response comes.)
#[tokio::test]
async fn a_delivery_is_acknowledged_and_recorded_without_being_processed() -> Result<()> {
    let h = harness().await?;
    sqlx::raw_sql(BREAK).execute(&h.database).await?;

    let (status, body) = h
        .post("ack-1", "installation", &installation_event(77, "acked"))
        .await?;

    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["accepted"], true, "{body}");
    assert_eq!(
        h.delivery("ack-1").await?,
        Delivery {
            status: "received".into(),
            error: None,
            has_payload: true,
            attempts: 0,
            next_attempt_at: None,
        },
        "recorded, not processed: {body}"
    );
    assert_eq!(h.installation(77).await?, None);
    Ok(())
}

/// Brief req 2: once the background task runs, an acknowledged delivery is
/// processed off the request path by the same processing as before, and ends
/// `processed`.
#[tokio::test]
async fn the_background_processor_processes_an_acknowledged_delivery() -> Result<()> {
    let h = harness().await?;
    let _processor = h.state.start_webhook_processor();

    let (status, body) = h
        .post(
            "background-1",
            "installation",
            &installation_event(78, "background"),
        )
        .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");

    assert_eq!(h.settled("background-1").await?, "processed");
    assert_eq!(h.installation(78).await?.as_deref(), Some("background"));
    Ok(())
}

/// #408: a revoked GitHub authorization is processed the first time for a
/// user the fleet history names. It ends their sessions and their API tokens
/// and keeps their row and the history.
#[tokio::test]
async fn a_revoked_authorization_signs_the_user_out_and_keeps_their_history() -> Result<()> {
    use gridops_core::api_tokens::{ApiTokenError, ApiTokenScope, ApiTokenService};
    let h = harness().await?;
    h.sign_in_admin().await?;
    let tokens = ApiTokenService::new(h.database.clone());
    let token = tokens
        .create(
            "admin-1",
            "ci",
            &[ApiTokenScope::FleetRead],
            now_millis() + HOUR,
        )
        .await?;
    tokens.authenticate(token.expose()).await?;
    sqlx::query(
        "UPDATE users SET access_token='sealed',access_token_expires_at=?1,
           refresh_token='sealed',refresh_token_expires_at=?1 WHERE id='admin-1'",
    )
    .bind(now_millis() + HOUR)
    .execute(&h.database)
    .await?;
    sqlx::query(
        "INSERT INTO fleet_events (id,actor_user_id,kind,created_at) VALUES ('event-1','admin-1','host_paused',1)",
    )
    .execute(&h.database)
    .await?;
    let _processor = h.state.start_webhook_processor();

    let (status, body) = h
        .post(
            "revoked-1",
            "github_app_authorization",
            &json!({ "action": "revoked", "sender": { "id": 1, "login": "admin-1" } }),
        )
        .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");

    h.settled("revoked-1").await?;
    let delivery = h.delivery("revoked-1").await?;
    assert_eq!(delivery.status, "processed", "{delivery:?}");
    let left: (i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM users WHERE id='admin-1'),
                (SELECT COUNT(*) FROM sessions WHERE user_id='admin-1'),
                (SELECT COUNT(*) FROM fleet_events WHERE actor_user_id='admin-1')",
    )
    .fetch_one(&h.database)
    .await?;
    assert_eq!(left, (1, 0, 1), "user, sessions, events");
    let stored: (String, Option<i64>, Option<String>, Option<i64>) = sqlx::query_as(
        "SELECT access_token,access_token_expires_at,refresh_token,refresh_token_expires_at
           FROM users WHERE id='admin-1'",
    )
    .fetch_one(&h.database)
    .await?;
    assert_eq!(
        stored,
        (String::new(), Some(0), None, None),
        "GitHub tokens"
    );
    assert!(matches!(
        tokens.authenticate(token.expose()).await,
        Err(ApiTokenError::AuthenticationFailed)
    ));
    Ok(())
}

/// #408: a revocation that failed an hour ago and is retried now does not
/// touch a user who has signed in again since.
#[tokio::test]
async fn a_revocation_retried_late_spares_a_user_who_signed_in_again() -> Result<()> {
    use gridops_core::api_tokens::{ApiTokenScope, ApiTokenService};
    let h = harness().await?;
    h.sign_in_admin().await?;
    let tokens = ApiTokenService::new(h.database.clone());
    let token = tokens
        .create(
            "admin-1",
            "ci",
            &[ApiTokenScope::FleetRead],
            now_millis() + HOUR,
        )
        .await?;
    sqlx::query(
        "INSERT INTO webhook_deliveries (id,event,action,signature_valid,status,payload,received_at,attempts)
         VALUES ('late-1','github_app_authorization','revoked',1,'failed',?,?,1)",
    )
    .bind(json!({ "action": "revoked", "sender": { "id": 1, "login": "admin-1" } }).to_string())
    .bind(now_millis() - HOUR)
    .execute(&h.database)
    .await?;

    h.sweep().await?;

    assert_eq!(h.status("late-1").await?, "processed");
    let sessions: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sessions WHERE user_id='admin-1'")
        .fetch_one(&h.database)
        .await?;
    assert_eq!(sessions, 1);
    tokens.authenticate(token.expose()).await?;
    Ok(())
}

/// #408: whoever installed the App can revoke it without ever having signed
/// in to `GridOps`. There is nothing to do, so the delivery ends `processed`.
#[tokio::test]
async fn a_revocation_by_an_unknown_user_is_processed_and_changes_nothing() -> Result<()> {
    let h = harness().await?;
    h.sign_in_admin().await?;
    let _processor = h.state.start_webhook_processor();
    let (status, body) = h
        .post(
            "unknown-1",
            "github_app_authorization",
            &json!({ "action": "revoked", "sender": { "id": 99, "login": "stranger" } }),
        )
        .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");

    h.settled("unknown-1").await?;
    let delivery = h.delivery("unknown-1").await?;
    assert_eq!(delivery.status, "processed", "{delivery:?}");
    let left: (i64, i64) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM users),(SELECT COUNT(*) FROM sessions WHERE user_id='admin-1')",
    )
    .fetch_one(&h.database)
    .await?;
    assert_eq!(left, (1, 1), "users, the other user's sessions");
    Ok(())
}

// ---------------------------------------------------------------------------
// The sweep
// ---------------------------------------------------------------------------

/// Brief req 3: a delivery whose processing fails is `failed` with its error
/// and one attempt, and is not retried before its backoff is over. Once due,
/// the sweep retries it, and when processing now succeeds it ends
/// `processed`, its error cleared.
#[tokio::test]
async fn the_sweep_retries_a_failed_delivery_after_its_backoff_until_it_is_processed() -> Result<()>
{
    let h = harness().await?;
    h.stored(
        "retry-1",
        "received",
        true,
        now_millis() - HOUR,
        &installation_event(80, "retried"),
    )
    .await?;
    sqlx::raw_sql(BREAK).execute(&h.database).await?;

    let before = now_millis();
    h.sweep().await?;
    let failed = h.delivery("retry-1").await?;
    assert_eq!(
        (failed.status.as_str(), failed.attempts, failed.has_payload),
        ("failed", 1, true),
        "{failed:?}"
    );
    assert!(
        failed
            .error
            .as_deref()
            .is_some_and(|error| error.contains("installations refused by the test")),
        "the error is kept: {failed:?}"
    );
    assert!(
        failed.next_attempt_at.is_some_and(|at| at > before),
        "the next attempt waits for a backoff: {failed:?}"
    );

    // Not due yet: the next pass leaves it alone.
    h.sweep().await?;
    assert_eq!(
        h.delivery("retry-1").await?,
        failed,
        "retried before its backoff"
    );

    sqlx::raw_sql(MEND).execute(&h.database).await?;
    h.due("retry-1").await?;
    h.sweep().await?;
    let processed = h.delivery("retry-1").await?;
    assert_eq!(
        (processed.status.as_str(), processed.error.as_deref()),
        ("processed", None),
        "{processed:?}"
    );
    assert_eq!(h.installation(80).await?.as_deref(), Some("retried"));
    Ok(())
}

/// Brief req 3: retries are bounded. A delivery that keeps failing, its next
/// attempt made due before every pass, stops being retried after its last
/// attempt, and stays `failed` with its error, its payload and its attempt
/// count.
#[tokio::test]
async fn the_sweep_gives_up_after_the_last_attempt_and_keeps_the_delivery_failed() -> Result<()> {
    let h = harness().await?;
    h.stored(
        "doomed-1",
        "received",
        true,
        now_millis() - HOUR,
        &installation_event(81, "doomed"),
    )
    .await?;
    sqlx::raw_sql(BREAK).execute(&h.database).await?;

    let mut attempts = Vec::new();
    for _ in 0..40 {
        h.due("doomed-1").await?;
        h.sweep().await?;
        attempts.push(h.delivery("doomed-1").await?.attempts);
    }

    let last = h.delivery("doomed-1").await?;
    assert!(
        last.status == "failed" && last.has_payload && last.error.is_some(),
        "the delivery stays failed with its error and payload: {last:?}"
    );
    let limit = last.attempts;
    assert!(
        (2..=30).contains(&limit),
        "the delivery is retried, a bounded number of times: {attempts:?}"
    );
    assert_eq!(
        &attempts[30..],
        [limit; 10],
        "no attempt after the last one: {attempts:?}"
    );
    Ok(())
}

/// Brief req 3 and A finding 9: a pass takes the signed deliveries still
/// `received` past the grace, and the `failed` ones whose next attempt is
/// due. It leaves alone a `received` delivery younger than the grace (the
/// background task has it), an unsigned one, a `failed` one not yet due, and
/// every other status.
#[tokio::test]
async fn the_sweep_takes_only_signed_received_deliveries_past_the_grace_and_due_failed_ones()
-> Result<()> {
    let h = harness().await?;
    let now = now_millis();
    let old = now - HOUR;
    // (delivery, status, signed, received at, installation, taken)
    let cases = [
        ("old-received", "received", true, old, 101, true),
        ("fresh-received", "received", true, now, 102, false),
        ("unsigned-received", "received", false, old, 103, false),
        ("due-failed", "failed", true, old, 104, true),
        ("waiting-failed", "failed", true, old, 105, false),
        ("processed", "processed", true, old, 106, false),
        ("rejected", "rejected", false, old, 107, false),
        ("dismissed", "dismissed", true, old, 108, false),
    ];
    for (id, status, signed, at, installation, _) in cases {
        h.stored(
            id,
            status,
            signed,
            at,
            &installation_event(installation, id),
        )
        .await?;
    }
    h.due("due-failed").await?;
    h.next_attempt("waiting-failed", now + HOUR).await?;

    h.sweep().await?;

    for (id, status, _, _, installation, taken) in cases {
        let after = h.status(id).await?;
        let recorded = h.installation(installation).await?.is_some();
        if taken {
            assert_eq!(
                (after.as_str(), recorded),
                ("processed", true),
                "{id} is swept"
            );
        } else {
            assert_eq!(
                (after.as_str(), recorded),
                (status, false),
                "{id} is left alone"
            );
        }
    }
    Ok(())
}

/// Brief req 3: leftovers are replayed oldest first, so of three events about
/// one installation, inserted newest first, the newest is the one that
/// stands.
#[tokio::test]
async fn the_sweep_replays_leftover_deliveries_oldest_first() -> Result<()> {
    let h = harness().await?;
    let now = now_millis();
    for (id, login, age) in [
        ("third", "third", HOUR),
        ("second", "second", 2 * HOUR),
        ("first", "first", 3 * HOUR),
    ] {
        h.stored(
            id,
            "received",
            true,
            now - age,
            &installation_event(90, login),
        )
        .await?;
    }

    h.sweep().await?;

    for id in ["first", "second", "third"] {
        assert_eq!(h.status(id).await?, "processed", "{id}");
    }
    assert_eq!(h.installation(90).await?.as_deref(), Some("third"));
    Ok(())
}

/// A ruling 7: every pass records that the sweep has run, in the
/// `lastWebhookSweepAt` setting, which the reconciler waits for before it
/// clears any payload (#343). An empty pass records it too.
#[tokio::test]
async fn each_sweep_pass_records_that_the_sweep_has_run() -> Result<()> {
    let h = harness().await?;
    let marker = || {
        sqlx::query_scalar::<_, String>("SELECT value FROM settings WHERE key='lastWebhookSweepAt'")
            .fetch_optional(&h.database)
    };
    assert_eq!(marker().await?, None);

    h.sweep().await?;

    assert!(marker().await?.is_some(), "the pass is recorded");
    Ok(())
}

// ---------------------------------------------------------------------------
// Visibility
// ---------------------------------------------------------------------------

/// Brief req 5, A ruling 8: the overview raises an alert, next to the failed
/// deliveries one, for the deliveries still `received` past the grace, scoped
/// to the installations the user can see as that one is. A delivery younger
/// than the grace is not counted.
#[tokio::test]
async fn the_overview_alerts_on_deliveries_waiting_past_the_grace() -> Result<()> {
    let h = harness().await?;
    let cookie = h.sign_in_admin().await?;
    let now = now_millis();
    // Counted: no installation, received an hour ago.
    sqlx::query(
        "INSERT INTO webhook_deliveries (id,event,signature_valid,status,payload,received_at)
         VALUES ('stale',?,1,'received','{}',?)",
    )
    .bind("ping")
    .bind(now - HOUR)
    .execute(&h.database)
    .await?;
    // Not counted: just received, or of an installation the user cannot see.
    sqlx::query(
        "INSERT INTO webhook_deliveries (id,event,signature_valid,status,payload,received_at,installation_id)
         VALUES ('fresh','ping',1,'received','{}',?,NULL),
                ('elsewhere','ping',1,'received','{}',?,999)",
    )
    .bind(now)
    .bind(now - HOUR)
    .execute(&h.database)
    .await?;

    let request = Request::builder()
        .method(Method::GET)
        .uri("/api/v1/overview")
        .header(header::COOKIE, &cookie)
        .body(Body::empty())?;
    let (status, body) = h.respond(request).await?;
    assert_eq!(status, StatusCode::OK, "{body}");

    let alerts = body["slo"]["alerts"]
        .as_array()
        .with_context(|| format!("the overview has alerts: {body}"))?;
    let waiting: Vec<&Value> = alerts
        .iter()
        .filter(|alert| {
            alert["href"] == "/webhooks"
                && alert["title"]
                    .as_str()
                    .is_some_and(|title| title.contains("waiting"))
        })
        .collect();
    assert_eq!(waiting.len(), 1, "one waiting alert: {alerts:?}");
    let title = waiting[0]["title"].as_str().unwrap_or_default();
    assert!(
        title.starts_with("1 webhook delivery "),
        "it counts the one stale delivery: {title}"
    );
    Ok(())
}
