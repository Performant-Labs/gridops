//! Authenticates `GridOps` sessions and owns legacy activity refresh behavior.
//! Read-only callers can share credential validation without updating session activity.

use axum::{
    Json,
    extract::{FromRequestParts, Path, State},
    http::{HeaderMap, StatusCode, header, request::Parts},
    response::{IntoResponse, Response},
};
use gridops_core::{
    crypto::hash_token,
    models::{Alerts, Viewer},
    now_millis,
};
use rand::RngExt as _;
use serde::Deserialize;
use sqlx::{Row as _, SqlitePool};

use crate::{
    error::{ApiError, ApiResult},
    state::AppState,
};

const SESSION_COOKIE: &str = "gridops_session";
const SESSION_TTL_MILLIS: i64 = 30 * 24 * 60 * 60 * 1_000;

#[derive(Clone, Debug)]
pub struct AuthUser {
    pub id: String,
    pub login: String,
    pub github_id: i64,
    pub role: String,
    /// Set when the request authenticated with a scoped API token of this
    /// user instead of a session (pool routes only); audit rows then name it.
    pub via_token: Option<TokenActor>,
}

/// The API token a request acted through: its id and name, never its secret.
#[derive(Clone, Debug)]
pub struct TokenActor {
    pub id: String,
    pub name: String,
}

pub struct OptionalAuth(pub Option<AuthUser>);

pub(crate) struct AuthenticatedSession {
    pub(crate) user: AuthUser,
    pub(crate) session_id: String,
}

#[derive(Deserialize)]
pub struct UserRoleInput {
    role: String,
}

impl FromRequestParts<AppState> for AuthUser {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let session = authenticate_session(parts, state).await?;
        sqlx::query("UPDATE sessions SET last_seen_at = ? WHERE id = ?")
            .bind(now_millis())
            .bind(&session.session_id)
            .execute(&state.database)
            .await?;
        Ok(session.user)
    }
}

/// Verifies the signed session cookie and resolves its active user without mutating activity.
pub(crate) async fn authenticate_session(
    parts: &Parts,
    state: &AppState,
) -> Result<AuthenticatedSession, ApiError> {
    let value = cookie(
        parts
            .headers
            .get(header::COOKIE)
            .and_then(|value| value.to_str().ok()),
        SESSION_COOKIE,
    )
    .ok_or(ApiError::Unauthorized)?;
    let (token, signature) = value.split_once('.').ok_or(ApiError::Unauthorized)?;
    if !state.vault.verify(token, signature) {
        return Err(ApiError::Unauthorized);
    }
    let row = sqlx::query(
        r#"
            SELECT u.id, u.login, u.github_id, u.role, s.id AS session_id, s.expires_at
            FROM sessions s JOIN users u ON u.id = s.user_id
            WHERE s.token_hash = ?
        "#,
    )
    .bind(hash_token(token))
    .fetch_optional(&state.database)
    .await?;
    let Some(row) = row else {
        return Err(ApiError::Unauthorized);
    };
    if row.get::<i64, _>("expires_at") <= now_millis() {
        return Err(ApiError::Unauthorized);
    }
    Ok(AuthenticatedSession {
        user: AuthUser {
            id: row.get("id"),
            login: row.get("login"),
            github_id: row.get("github_id"),
            role: row.get("role"),
            via_token: None,
        },
        session_id: row.get("session_id"),
    })
}

impl FromRequestParts<AppState> for OptionalAuth {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        match AuthUser::from_request_parts(parts, state).await {
            Ok(user) => Ok(Self(Some(user))),
            Err(ApiError::Unauthorized) => Ok(Self(None)),
            Err(error) => Err(error),
        }
    }
}

pub async fn session(
    State(state): State<AppState>,
    OptionalAuth(user): OptionalAuth,
) -> ApiResult<Json<Option<Viewer>>> {
    let viewer = match user {
        Some(user) => Some(load_viewer(&state, &user).await?),
        None => None,
    };
    Ok(Json(viewer))
}

pub async fn me(State(state): State<AppState>, user: AuthUser) -> ApiResult<Json<Viewer>> {
    Ok(Json(load_viewer(&state, &user).await?))
}

async fn load_viewer(state: &AppState, user: &AuthUser) -> ApiResult<Viewer> {
    let profile = sqlx::query("SELECT name, email, avatar_url FROM users WHERE id = ?")
        .bind(&user.id)
        .fetch_one(&state.database)
        .await?;
    let alerts = sqlx::query(r#"
      SELECT
        (SELECT COUNT(*) FROM runners r JOIN runner_pools p ON p.id=r.pool_id
          WHERE r.deleted_at IS NULL AND r.status='failed'
            AND EXISTS (SELECT 1 FROM runner_pool_installations mapped WHERE mapped.pool_id=p.id)
            AND NOT EXISTS (
              SELECT 1 FROM runner_pool_installations mapped WHERE mapped.pool_id=p.id
                AND NOT EXISTS (SELECT 1 FROM user_installations access
                  WHERE access.user_id=? AND access.installation_id=mapped.installation_id)
            )) AS failed_runners,
        (SELECT COUNT(*) FROM webhook_deliveries wd WHERE wd.status IN ('failed','rejected') AND (wd.installation_id IS NULL OR EXISTS (SELECT 1 FROM user_installations ui WHERE ui.installation_id=wd.installation_id AND ui.user_id=?))) AS failed_webhooks,
        (SELECT COUNT(*) FROM workflow_jobs wj JOIN workflow_runs wr ON wr.id=wj.run_id JOIN repositories repo ON repo.id=wr.repository_id JOIN user_installations ui ON ui.installation_id=repo.installation_id WHERE ui.user_id=? AND wj.status IN ('queued','waiting','pending','requested') AND wr.status!='completed') AS queued_jobs,
        (SELECT COUNT(*) FROM github_runner_cleanup cleanup JOIN user_installations ui ON ui.installation_id=cleanup.installation_id WHERE ui.user_id=?) AS deferred_runner_cleanup
    "#).bind(&user.id).bind(&user.id).bind(&user.id).bind(&user.id).fetch_one(&state.database).await?;
    Ok(Viewer {
        id: user.id.clone(),
        github_id: user.github_id,
        login: user.login.clone(),
        name: profile.try_get("name")?,
        email: profile.try_get("email")?,
        avatar_url: profile.try_get("avatar_url")?,
        role: user.role.clone(),
        alerts: Alerts {
            failed_runners: alerts.get("failed_runners"),
            failed_webhooks: alerts.get("failed_webhooks"),
            queued_jobs: alerts.get("queued_jobs"),
            deferred_runner_cleanup: alerts.get("deferred_runner_cleanup"),
        },
    })
}

pub fn require_system_admin(user: &AuthUser) -> ApiResult<()> {
    if user.role == "admin" {
        Ok(())
    } else {
        Err(ApiError::Forbidden)
    }
}

pub async fn assert_installation_admin(
    state: &AppState,
    user: &AuthUser,
    installation_id: i64,
) -> ApiResult<()> {
    let permission = sqlx::query_scalar::<_, String>(
        r#"SELECT ui.permission FROM user_installations ui
          JOIN installations i ON i.id=ui.installation_id
          WHERE ui.user_id=? AND ui.installation_id=? AND i.suspended_at IS NULL
          LIMIT 1"#,
    )
    .bind(&user.id)
    .bind(installation_id)
    .fetch_optional(&state.database)
    .await?;
    if permission
        .as_deref()
        .is_some_and(|permission| can_administer_installation(&user.role, permission))
    {
        Ok(())
    } else {
        Err(ApiError::Forbidden)
    }
}

pub async fn assert_pool_admin(state: &AppState, user: &AuthUser, pool_id: &str) -> ApiResult<()> {
    let inaccessible = sqlx::query_scalar::<_, i64>(
        r#"SELECT COUNT(*) FROM runner_pool_installations pool_installation
          JOIN installations installation ON installation.id=pool_installation.installation_id
          LEFT JOIN user_installations access ON access.installation_id=pool_installation.installation_id
            AND access.user_id=?
          WHERE pool_installation.pool_id=? AND (
            installation.suspended_at IS NOT NULL OR access.installation_id IS NULL OR
            (?<>'admin' AND access.permission<>'admin')
          )"#,
    )
    .bind(&user.id)
    .bind(pool_id)
    .bind(&user.role)
    .fetch_one(&state.database)
    .await?;
    let installations = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM runner_pool_installations WHERE pool_id=?",
    )
    .bind(pool_id)
    .fetch_one(&state.database)
    .await?;
    if installations > 0 && inaccessible == 0 {
        Ok(())
    } else {
        Err(ApiError::Forbidden)
    }
}

fn can_administer_installation(system_role: &str, installation_permission: &str) -> bool {
    system_role == "admin" || installation_permission == "admin"
}

fn valid_system_role(role: &str) -> bool {
    matches!(role, "admin" | "member")
}

pub async fn logout(
    State(state): State<AppState>,
    headers: HeaderMap,
    user: AuthUser,
) -> ApiResult<Response> {
    assert_same_origin(&state, &headers)?;
    if let Some(value) = cookie(
        headers
            .get(header::COOKIE)
            .and_then(|value| value.to_str().ok()),
        SESSION_COOKIE,
    ) && let Some((token, _)) = value.split_once('.')
    {
        sqlx::query("DELETE FROM sessions WHERE token_hash = ?")
            .bind(hash_token(token))
            .execute(&state.database)
            .await?;
    }
    let mut response = StatusCode::NO_CONTENT.into_response();
    response.headers_mut().insert(
        header::SET_COOKIE,
        clear_cookie(&state)?
            .parse()
            .map_err(|error| ApiError::Internal(anyhow::Error::new(error)))?,
    );
    audit(
        &state,
        &user,
        "auth.logout",
        "user",
        Some(&user.id),
        serde_json::json!({}),
    )
    .await?;
    Ok(response)
}

pub async fn update_user_role(
    State(state): State<AppState>,
    Path(target_user_id): Path<String>,
    headers: HeaderMap,
    user: AuthUser,
    Json(input): Json<UserRoleInput>,
) -> ApiResult<Json<serde_json::Value>> {
    assert_same_origin(&state, &headers)?;
    require_system_admin(&user)?;
    if !valid_system_role(&input.role) {
        return Err(ApiError::BadRequest(
            "A user role must be admin or member.".into(),
        ));
    }
    let target = sqlx::query("SELECT login,role FROM users WHERE id=?")
        .bind(&target_user_id)
        .fetch_optional(&state.database)
        .await?
        .ok_or_else(|| ApiError::NotFound("GridOps user does not exist.".into()))?;
    let previous_role = target.get::<String, _>("role");
    if previous_role == input.role {
        return Ok(Json(serde_json::json!({ "ok": true })));
    }

    persist_user_role(
        &state.database,
        &target_user_id,
        &previous_role,
        &input.role,
    )
    .await?;
    audit(
        &state,
        &user,
        "user.role_updated",
        "user",
        Some(&target_user_id),
        serde_json::json!({
            "login": target.get::<String, _>("login"),
            "previousRole": previous_role,
            "role": input.role,
        }),
    )
    .await?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

async fn persist_user_role(
    database: &SqlitePool,
    target_user_id: &str,
    previous_role: &str,
    role: &str,
) -> ApiResult<()> {
    let result = if previous_role == "admin" && role == "member" {
        sqlx::query(
            r#"UPDATE users SET role='member',updated_at=?
               WHERE id=? AND role='admin'
                 AND (SELECT COUNT(*) FROM users WHERE role='admin') > 1"#,
        )
        .bind(now_millis())
        .bind(target_user_id)
        .execute(database)
        .await?
    } else {
        sqlx::query("UPDATE users SET role=?,updated_at=? WHERE id=?")
            .bind(role)
            .bind(now_millis())
            .bind(target_user_id)
            .execute(database)
            .await?
    };
    if result.rows_affected() != 1 {
        return Err(ApiError::Conflict(
            "GridOps must retain at least one system administrator.".into(),
        ));
    }
    Ok(())
}

/// Gives a user who has just signed in a session and returns its cookie.
/// `Unauthorized` when the user holds no GitHub token: their authorization was
/// revoked while they signed in (#408).
pub async fn create_session(
    state: &AppState,
    user_id: &str,
    user_agent: Option<&str>,
) -> ApiResult<String> {
    let token = random_token(32);
    let id = uuid::Uuid::new_v4().to_string();
    let now = now_millis();
    let created = sqlx::query(
        "INSERT INTO sessions (id,token_hash,user_id,user_agent,expires_at,last_seen_at,created_at)
         SELECT ?,?,id,?,?,?,? FROM users WHERE id=? AND access_token<>''",
    )
    .bind(id)
    .bind(hash_token(&token))
    .bind(user_agent)
    .bind(now + SESSION_TTL_MILLIS)
    .bind(now)
    .bind(now)
    .bind(user_id)
    .execute(&state.database)
    .await?;
    if created.rows_affected() == 0 {
        return Err(ApiError::Unauthorized);
    }
    let signed = format!(
        "{token}.{}",
        state.vault.sign(&token).map_err(ApiError::Internal)?
    );
    Ok(format!(
        "{SESSION_COOKIE}={signed}; Path=/; HttpOnly; SameSite=Lax; Max-Age={};{}",
        SESSION_TTL_MILLIS / 1_000,
        if state.config.base_url().scheme() == "https" {
            " Secure;"
        } else {
            ""
        }
    ))
}

pub fn assert_same_origin(state: &AppState, headers: &HeaderMap) -> ApiResult<()> {
    if let Some(origin) = headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok())
    {
        let expected = state.config.base_url().origin().ascii_serialization();
        if origin != expected {
            return Err(ApiError::Forbidden);
        }
    }
    Ok(())
}

pub fn random_token(bytes: usize) -> String {
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
    let mut value = vec![0_u8; bytes];
    rand::rng().fill(&mut value[..]);
    URL_SAFE_NO_PAD.encode(value)
}

fn cookie<'a>(header: Option<&'a str>, name: &str) -> Option<&'a str> {
    header?
        .split(';')
        .filter_map(|part| part.trim().split_once('='))
        .find_map(|(key, value)| (key == name).then_some(value))
}

fn clear_cookie(state: &AppState) -> anyhow::Result<String> {
    Ok(format!(
        "{SESSION_COOKIE}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0;{}",
        if state.config.base_url().scheme() == "https" {
            " Secure;"
        } else {
            ""
        }
    ))
}

pub async fn audit(
    state: &AppState,
    user: &AuthUser,
    action: &str,
    target_type: &str,
    target_id: Option<&str>,
    metadata: serde_json::Value,
) -> ApiResult<()> {
    let mut connection = state.database.acquire().await?;
    audit_in(
        &mut connection,
        user,
        action,
        target_type,
        target_id,
        metadata,
    )
    .await
}

/// [`audit`] on `connection`: run on a write's own transaction, the audit
/// event commits with the write or not at all (#240).
pub async fn audit_in(
    connection: &mut sqlx::SqliteConnection,
    user: &AuthUser,
    action: &str,
    target_type: &str,
    target_id: Option<&str>,
    metadata: serde_json::Value,
) -> ApiResult<()> {
    let (actor_label, metadata) = audit_actor(user, metadata);
    sqlx::query("INSERT INTO audit_events (id,actor_user_id,actor_label,action,target_type,target_id,metadata,created_at) VALUES (?,?,?,?,?,?,?,?)")
        .bind(uuid::Uuid::new_v4().to_string()).bind(&user.id).bind(actor_label).bind(action).bind(target_type).bind(target_id)
        .bind(metadata.to_string()).bind(now_millis()).execute(&mut *connection).await?;
    Ok(())
}

/// The audit label and metadata for `user`: their login, or for a token
/// request `"<login> (token: <name>)"` with `viaApiToken: {id, name}` added
/// to the metadata, exactly as the fleet registry records token actions.
fn audit_actor(user: &AuthUser, mut metadata: serde_json::Value) -> (String, serde_json::Value) {
    let Some(token) = &user.via_token else {
        return (user.login.clone(), metadata);
    };
    if let Some(object) = metadata.as_object_mut() {
        object.insert(
            "viaApiToken".to_owned(),
            serde_json::json!({ "id": token.id, "name": token.name }),
        );
    }
    (format!("{} (token: {})", user.login, token.name), metadata)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gridops_core::connect_database_path;

    fn user(role: &str) -> AuthUser {
        AuthUser {
            id: "user-1".into(),
            login: "octocat".into(),
            github_id: 1,
            role: role.into(),
            via_token: None,
        }
    }

    #[test]
    fn a_token_request_is_audited_with_the_token_and_a_session_as_before() {
        let session = user("admin");
        let (label, metadata) = audit_actor(&session, serde_json::json!({"name": "pool"}));
        assert_eq!(label, "octocat");
        assert_eq!(metadata, serde_json::json!({"name": "pool"}));

        let token = AuthUser {
            via_token: Some(TokenActor {
                id: "token-1".into(),
                name: "pool-bot".into(),
            }),
            ..user("admin")
        };
        let (label, metadata) = audit_actor(&token, serde_json::json!({"name": "pool"}));
        assert_eq!(label, "octocat (token: pool-bot)");
        assert_eq!(
            metadata,
            serde_json::json!({"name": "pool", "viaApiToken": {"id": "token-1", "name": "pool-bot"}})
        );
    }

    #[test]
    fn system_policy_requires_an_administrator() {
        assert!(require_system_admin(&user("admin")).is_ok());
        assert!(matches!(
            require_system_admin(&user("member")),
            Err(ApiError::Forbidden)
        ));
    }

    #[test]
    fn installation_policy_accepts_system_or_installation_administrators() {
        assert!(can_administer_installation("admin", "read"));
        assert!(can_administer_installation("member", "admin"));
        assert!(!can_administer_installation("member", "read"));
    }

    #[test]
    fn system_roles_are_closed_to_known_values() {
        assert!(valid_system_role("admin"));
        assert!(valid_system_role("member"));
        assert!(!valid_system_role("owner"));
        assert!(!valid_system_role(""));
    }

    #[tokio::test]
    async fn the_last_system_administrator_cannot_be_demoted() -> anyhow::Result<()> {
        let directory_temp = tempfile::Builder::new()
            .prefix("gridops-role-test-")
            .tempdir()?;
        let directory = directory_temp.path().to_path_buf();
        let database = connect_database_path(&directory.join("gridops.sqlite")).await?;
        sqlx::query("INSERT INTO users (id,github_id,login,access_token,role,last_login_at,created_at,updated_at) VALUES ('admin-1',1,'octocat','sealed','admin',1,1,1)")
            .execute(&database)
            .await?;

        assert!(matches!(
            persist_user_role(&database, "admin-1", "admin", "member").await,
            Err(ApiError::Conflict(_))
        ));
        assert_eq!(
            sqlx::query_scalar::<_, String>("SELECT role FROM users WHERE id='admin-1'")
                .fetch_one(&database)
                .await?,
            "admin"
        );

        sqlx::query("INSERT INTO users (id,github_id,login,access_token,role,last_login_at,created_at,updated_at) VALUES ('admin-2',2,'hubot','sealed','admin',1,1,1)")
            .execute(&database)
            .await?;
        persist_user_role(&database, "admin-1", "admin", "member").await?;
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM users WHERE role='admin'")
                .fetch_one(&database)
                .await?,
            1
        );

        database.close().await;
        directory_temp.close()?;
        Ok(())
    }
}
