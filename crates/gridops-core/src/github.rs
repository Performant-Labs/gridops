use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, SystemTime},
};

use anyhow::{Context, Result, bail};
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use reqwest::{Method, StatusCode};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use tokio::sync::RwLock;

use crate::{Config, now_millis};

const API_VERSION: &str = "2026-03-10";

#[derive(Clone)]
pub struct GitHubClient {
    http: reqwest::Client,
    config: Config,
    installation_tokens: Arc<RwLock<HashMap<i64, CachedToken>>>,
}

#[derive(Clone)]
struct CachedToken {
    app_id: String,
    token: String,
    expires_at: i64,
}

#[derive(Serialize)]
struct AppClaims {
    iat: i64,
    exp: i64,
    iss: String,
}

impl GitHubClient {
    pub fn new(config: Config) -> Result<Self> {
        let http = reqwest::Client::builder()
            .user_agent("GridOps/0.1")
            .redirect(reqwest::redirect::Policy::none())
            // A pass of the reconciler waits for its answers. The second is between two
            // parts of an answer, so a long download is not cut off.
            .connect_timeout(std::time::Duration::from_secs(10))
            .read_timeout(std::time::Duration::from_secs(30))
            .build()?;
        Ok(Self {
            http,
            config,
            installation_tokens: Arc::new(RwLock::new(HashMap::new())),
        })
    }

    pub async fn request<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        token: &str,
        body: Option<Value>,
    ) -> Result<T> {
        let response = self.send(method, path, token, body).await?;
        if response.status() == StatusCode::NO_CONTENT {
            return serde_json::from_value(Value::Null)
                .context("expected an empty GitHub response");
        }
        response.json().await.context("invalid GitHub response")
    }

    fn api_request(&self, method: Method, path: &str, token: &str) -> reqwest::RequestBuilder {
        api_request(
            &self.http,
            self.config.github_api_url().as_str(),
            method,
            path,
            token,
        )
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        token: &str,
        body: Option<Value>,
    ) -> Result<reqwest::Response> {
        let mut request = self.api_request(method, path, token);
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await?;
        if !response.status().is_success() {
            let answer = GitHubAnswer::read(response).await?;
            let body = String::from_utf8_lossy(&answer.body);
            let details = body.chars().take(500).collect::<String>();
            let message = format!("GitHub API request failed ({}): {details}", answer.status);
            return Err(answer.refused(message).into());
        }
        Ok(response)
    }

    /// The user's membership in `org`, read with the user's own token.
    /// `Ok(None)` when GitHub answers 404, which is how it reports "not a
    /// member"; any other failure is an error, never a guess.
    pub async fn organization_membership(
        &self,
        org: &str,
        token: &str,
    ) -> Result<Option<GitHubOrganizationMembership>> {
        let response = self
            .api_request(Method::GET, &format!("/user/memberships/orgs/{org}"), token)
            .send()
            .await?;
        let status = response.status();
        if status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !status.is_success() {
            bail!("GitHub membership lookup failed ({status})");
        }
        Ok(Some(
            response
                .json()
                .await
                .context("invalid GitHub membership response")?,
        ))
    }

    pub async fn get<T: DeserializeOwned>(&self, path: &str, token: &str) -> Result<T> {
        self.request(Method::GET, path, token, None).await
    }

    pub async fn post<T: DeserializeOwned>(
        &self,
        path: &str,
        token: &str,
        body: Value,
    ) -> Result<T> {
        self.request(Method::POST, path, token, Some(body)).await
    }

    pub async fn post_empty(&self, path: &str, token: &str, body: Value) -> Result<()> {
        self.send(Method::POST, path, token, Some(body)).await?;
        Ok(())
    }

    pub async fn delete(&self, path: &str, token: &str) -> Result<()> {
        match self.try_delete(path, token).await? {
            None => Ok(()),
            Some((status, details)) => delete_failed(status, &details),
        }
    }

    /// Removes a self-hosted runner's registration. `Ok(false)` when GitHub
    /// refuses because the runner is running a job.
    pub async fn remove_runner(&self, path: &str, token: &str) -> Result<bool> {
        match self.try_delete(path, token).await? {
            None => Ok(true),
            Some((StatusCode::UNPROCESSABLE_ENTITY, details))
                if details.contains("running a job") =>
            {
                Ok(false)
            }
            Some((status, details)) => delete_failed(status, &details),
        }
    }

    /// Removes a self-hosted runner's registration, and says whether that proves
    /// that the runner has no job and gets none (#434): GitHub refuses it while one
    /// runs. Its documentation does not say so, but production logs show it. Unlike for [`Self::remove_runner`], a 404 is an error: GitHub also
    /// answers so for what the caller may not see.
    pub async fn remove_runner_for_certain(
        &self,
        target: RunnerTarget<'_>,
        token: &str,
        runner_id: i64,
    ) -> Result<RunnerRemoval> {
        let path = match target {
            RunnerTarget::Repository { owner, repository } => {
                format!("/repos/{owner}/{repository}/actions/runners/{runner_id}")
            }
            RunnerTarget::Organization { organization } => {
                format!("/orgs/{organization}/actions/runners/{runner_id}")
            }
        };
        let response = self
            .api_request(Method::DELETE, &path, token)
            .send()
            .await?;
        let answer = GitHubAnswer::read(response).await?;
        if answer.status == StatusCode::NO_CONTENT {
            return Ok(RunnerRemoval::Removed);
        }
        if answer.status == StatusCode::UNPROCESSABLE_ENTITY
            && String::from_utf8_lossy(&answer.body).contains("running a job")
        {
            return Ok(RunnerRemoval::HasAJob);
        }
        Err(answer.refused(answer.reason()).into())
    }

    /// Sends a POST with no response body; the status and body when GitHub
    /// refused it.
    pub async fn try_post_empty(
        &self,
        path: &str,
        token: &str,
        body: Value,
    ) -> Result<Option<(StatusCode, String)>> {
        let response = self
            .api_request(Method::POST, path, token)
            .json(&body)
            .send()
            .await?;
        if response.status().is_success() {
            return Ok(None);
        }
        let status = response.status();
        Ok(Some((status, response.text().await.unwrap_or_default())))
    }

    /// Sends a DELETE; the status and body when GitHub refused it.
    async fn try_delete(&self, path: &str, token: &str) -> Result<Option<(StatusCode, String)>> {
        let response = self.api_request(Method::DELETE, path, token).send().await?;
        if response.status().is_success() || response.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let status = response.status();
        Ok(Some((status, response.text().await.unwrap_or_default())))
    }

    /// Sends a GET and answers what GitHub said, whatever the status, for a
    /// caller that must tell a rate limit, a refusal and a missing path
    /// apart (the cache-gate scan, #344). An error only when no answer came.
    pub async fn try_get(&self, path: &str, token: &str) -> Result<GitHubAnswer> {
        let response = self.api_request(Method::GET, path, token).send().await?;
        GitHubAnswer::read(response).await
    }

    pub async fn installation_token(&self, installation_id: i64) -> Result<Option<String>> {
        let (Some(app_id), Some(private_key)) = (
            self.config.github_app_id(),
            self.config.github_app_private_key(),
        ) else {
            return Ok(None);
        };
        self.installation_token_with_credentials(
            installation_id,
            app_id,
            private_key.expose_secret(),
        )
        .await
        .map(Some)
    }

    pub async fn installation_token_with_credentials(
        &self,
        installation_id: i64,
        app_id: &str,
        private_key: &str,
    ) -> Result<String> {
        if let Some(cached) = self.installation_tokens.read().await.get(&installation_id)
            && cached.app_id == app_id
            && cached.expires_at > now_millis() + 5 * 60_000
        {
            return Ok(cached.token.clone());
        }
        let jwt = app_jwt(app_id, private_key)?;
        let response: InstallationToken = self
            .post(
                &format!("/app/installations/{installation_id}/access_tokens"),
                &jwt,
                json!({}),
            )
            .await?;
        let expires_at =
            chrono::DateTime::parse_from_rfc3339(&response.expires_at)?.timestamp_millis();
        self.installation_tokens.write().await.insert(
            installation_id,
            CachedToken {
                app_id: app_id.to_owned(),
                token: response.token.clone(),
                expires_at,
            },
        );
        Ok(response.token)
    }

    /// The App's installation as GitHub has it now, asked as the App itself, which
    /// works while the installation is suspended.
    pub async fn installation_with_credentials(
        &self,
        installation_id: i64,
        app_id: &str,
        private_key: &str,
    ) -> Result<GitHubInstallation> {
        let jwt = app_jwt(app_id, private_key)?;
        self.get(&format!("/app/installations/{installation_id}"), &jwt)
            .await
    }

    /// The App as GitHub has it now, which follows renames and transfers.
    pub async fn app_with_credentials(&self, app_id: &str, private_key: &str) -> Result<GitHubApp> {
        let jwt = app_jwt(app_id, private_key)?;
        self.get("/app", &jwt).await
    }

    /// A token limited to one repository and the given permissions, for work
    /// that must not reach anything else the installation can. Never cached.
    pub async fn scoped_installation_token(
        &self,
        installation_id: i64,
        app_id: &str,
        private_key: &str,
        repository: &str,
        permissions: Value,
    ) -> Result<String> {
        match self
            .try_scoped_installation_token(
                installation_id,
                app_id,
                private_key,
                repository,
                permissions,
            )
            .await?
        {
            Ok(token) => Ok(token),
            Err(answer) => bail!(
                "GitHub API request failed ({}): {}",
                answer.status,
                String::from_utf8_lossy(&answer.body)
                    .chars()
                    .take(500)
                    .collect::<String>()
            ),
        }
    }

    /// [`Self::scoped_installation_token`], with GitHub's answer when it
    /// refused (`Ok(Err(answer))`), so a rate limit is told from a refusal
    /// (#344). An error only when no answer came, or a bad one.
    pub async fn try_scoped_installation_token(
        &self,
        installation_id: i64,
        app_id: &str,
        private_key: &str,
        repository: &str,
        permissions: Value,
    ) -> Result<std::result::Result<String, GitHubAnswer>> {
        let jwt = app_jwt(app_id, private_key)?;
        let response = self
            .api_request(
                Method::POST,
                &format!("/app/installations/{installation_id}/access_tokens"),
                &jwt,
            )
            .json(&json!({ "repositories": [repository], "permissions": permissions }))
            .send()
            .await?;
        let answer = GitHubAnswer::read(response).await?;
        if !answer.status.is_success() {
            return Ok(Err(answer));
        }
        let response: InstallationToken = answer.json().context("invalid GitHub response")?;
        Ok(Ok(response.token))
    }

    /// Asks GitHub for a just-in-time runner configuration.
    ///
    /// A runner's name is unique to its row, so a same-named registration that
    /// makes GitHub answer 409 is the leftover of an earlier attempt that
    /// registered upstream and then never started (a restart or an error
    /// between the two steps). Retrying with the same name can never succeed,
    /// so an offline, idle leftover is removed and the request is made again
    /// once. A leftover that is online or busy is a live runner and is left
    /// alone; the conflict is reported.
    pub async fn generate_jit_config(
        &self,
        target: RunnerTarget<'_>,
        token: &str,
        request: &JitRequest,
    ) -> Result<JitResponse> {
        let (collection, runners) = match target {
            RunnerTarget::Repository { owner, repository } => (
                format!("/repos/{owner}/{repository}/actions/runners/generate-jitconfig"),
                format!("/repos/{owner}/{repository}/actions/runners"),
            ),
            RunnerTarget::Organization { organization } => (
                format!("/orgs/{organization}/actions/runners/generate-jitconfig"),
                format!("/orgs/{organization}/actions/runners"),
            ),
        };
        let body = serde_json::to_value(request)?;
        let response = self
            .api_request(Method::POST, &collection, token)
            .json(&body)
            .send()
            .await?;
        if response.status().is_success() {
            return response.json().await.context("invalid GitHub response");
        }
        let status = response.status();
        let details = response.text().await.unwrap_or_default();
        if status == StatusCode::CONFLICT
            && let Some(leftover) = self.runner_by_name(target, token, &request.name).await?
            && leftover.status != "online"
            && !leftover.busy
            && self
                .remove_runner(&format!("{runners}/{}", leftover.id), token)
                .await?
        {
            tracing::warn!(
                runner = %request.name,
                github_runner_id = leftover.id,
                "removed a stale GitHub registration that blocked this runner"
            );
            return self.post(&collection, token, body).await;
        }
        bail!(
            "GitHub API request failed ({status}): {}",
            details.chars().take(500).collect::<String>()
        );
    }

    pub async fn generate_registration_token(
        &self,
        target: RunnerTarget<'_>,
        token: &str,
    ) -> Result<RegistrationToken> {
        let path = match target {
            RunnerTarget::Repository { owner, repository } => {
                format!("/repos/{owner}/{repository}/actions/runners/registration-token")
            }
            RunnerTarget::Organization { organization } => {
                format!("/orgs/{organization}/actions/runners/registration-token")
            }
        };
        self.post(&path, token, json!({})).await
    }

    /// One self-hosted runner, by its GitHub id. `Ok(None)` when GitHub answers
    /// 404: it does not know the runner. Any other answer but the runner, a
    /// rate limit included, is an error.
    pub async fn runner(
        &self,
        target: RunnerTarget<'_>,
        token: &str,
        runner_id: i64,
    ) -> Result<Option<JitRunner>> {
        let path = match target {
            RunnerTarget::Repository { owner, repository } => {
                format!("/repos/{owner}/{repository}/actions/runners/{runner_id}")
            }
            RunnerTarget::Organization { organization } => {
                format!("/orgs/{organization}/actions/runners/{runner_id}")
            }
        };
        let answer = self.try_get(&path, token).await?;
        if answer.status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !answer.status.is_success() {
            return Err(answer.refused(answer.reason()).into());
        }
        Ok(Some(answer.json()?))
    }

    pub async fn runner_by_name(
        &self,
        target: RunnerTarget<'_>,
        token: &str,
        name: &str,
    ) -> Result<Option<JitRunner>> {
        for page in 1..=100 {
            let path = match target {
                RunnerTarget::Repository { owner, repository } => {
                    format!("/repos/{owner}/{repository}/actions/runners?per_page=100&page={page}")
                }
                RunnerTarget::Organization { organization } => {
                    format!("/orgs/{organization}/actions/runners?per_page=100&page={page}")
                }
            };
            let response: RunnerPage = self.get(&path, token).await?;
            let final_page = response.runners.len() < 100;
            if let Some(runner) = response
                .runners
                .into_iter()
                .find(|runner| runner.name == name)
            {
                return Ok(Some(runner));
            }
            if final_page {
                break;
            }
        }
        Ok(None)
    }

    pub async fn runner_group_name(
        &self,
        organization: &str,
        runner_group_id: i64,
        token: &str,
    ) -> Result<String> {
        let group: RunnerGroup = self
            .get(
                &format!("/orgs/{organization}/actions/runner-groups/{runner_group_id}"),
                token,
            )
            .await?;
        Ok(group.name)
    }

    pub async fn runner_groups(&self, organization: &str, token: &str) -> Result<Vec<RunnerGroup>> {
        let mut groups = Vec::new();
        for page in 1..=100 {
            let response: RunnerGroupPage = self
                .get(
                    &format!("/orgs/{organization}/actions/runner-groups?per_page=100&page={page}"),
                    token,
                )
                .await?;
            let final_page = response.runner_groups.len() < 100;
            groups.extend(response.runner_groups);
            if final_page {
                break;
            }
        }
        Ok(groups)
    }
}

/// A request to GitHub's REST API at `base` (`https://api.github.com`, or a
/// GitHub Enterprise's), with `token` as its bearer and the headers GitHub
/// asks for.
fn api_request(
    http: &reqwest::Client,
    base: &str,
    method: Method,
    path: &str,
    token: &str,
) -> reqwest::RequestBuilder {
    let base = base.trim_end_matches('/');
    http.request(method, format!("{base}{path}"))
        .bearer_auth(token)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", API_VERSION)
}

#[derive(Deserialize)]
struct InstallationToken {
    token: String,
    expires_at: String,
}

/// What GitHub answered, whatever the status ([`GitHubClient::try_get`]).
/// Its `Debug` leaves the body out: a token's answer carries the token.
pub struct GitHubAnswer {
    pub status: StatusCode,
    /// A rate limit: a 429, or a 403 with `x-ratelimit-remaining: 0` (the
    /// primary limit) or a `retry-after` (a secondary one), or whose text says
    /// so. Any other 403 is a refusal, not a limit.
    pub rate_limited: bool,
    pub body: Vec<u8>,
}

impl GitHubAnswer {
    async fn read(response: reqwest::Response) -> Result<Self> {
        let status = response.status();
        let headers = response.headers();
        let header = |name: &str| {
            headers
                .get(name)
                .and_then(|value| value.to_str().ok())
                .map(str::trim)
        };
        let limit_headers =
            header("x-ratelimit-remaining") == Some("0") || header("retry-after").is_some();
        let body = response.bytes().await?.to_vec();
        let rate_limited = status == StatusCode::TOO_MANY_REQUESTS
            || (status == StatusCode::FORBIDDEN
                && (limit_headers
                    || String::from_utf8_lossy(&body)
                        .to_lowercase()
                        .contains("rate limit")));
        Ok(Self {
            status,
            rate_limited,
            body,
        })
    }

    fn refused(&self, message: String) -> GitHubRefused {
        GitHubRefused {
            status: self.status,
            rate_limited: self.rate_limited,
            message,
        }
    }

    /// The body as JSON.
    pub fn json<T: DeserializeOwned>(&self) -> Result<T> {
        Ok(serde_json::from_slice(&self.body)?)
    }

    /// Why GitHub refused, for a person: the status and GitHub's `message`
    /// (or the start of the body).
    #[must_use]
    pub fn reason(&self) -> String {
        let message = serde_json::from_slice::<Value>(&self.body)
            .ok()
            .and_then(|body| body.get("message")?.as_str().map(ToOwned::to_owned))
            .unwrap_or_else(|| String::from_utf8_lossy(&self.body).into_owned());
        let message: String = message.trim().chars().take(200).collect();
        if message.is_empty() {
            format!("GitHub answered {}", self.status)
        } else {
            format!("GitHub answered {}: {message}", self.status)
        }
    }
}

/// What [`GitHubClient::remove_runner_for_certain`] found.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RunnerRemoval {
    /// It is registered no more: it had no job, and can get none.
    Removed,
    HasAJob,
}

/// GitHub answered, but not with what was asked for: the source of the error a
/// call returns then, for a caller that must tell a refusal from an outage or a
/// rate limit (#434).
#[derive(Debug)]
pub struct GitHubRefused {
    pub status: StatusCode,
    /// See [`GitHubAnswer::rate_limited`].
    pub rate_limited: bool,
    message: String,
}

impl std::fmt::Display for GitHubRefused {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for GitHubRefused {}

impl std::fmt::Debug for GitHubAnswer {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("GitHubAnswer")
            .field("status", &self.status)
            .field("rate_limited", &self.rate_limited)
            .field("body_bytes", &self.body.len())
            .finish()
    }
}

/// An installation token [`mint_installation_token`] got, and when GitHub
/// said it expires.
pub struct MintedToken {
    pub token: SecretString,
    pub expires_at: SystemTime,
}

/// Mints a token of the App `app_id`'s installation `installation_id`, signed
/// with the App's `private_key` (PEM), asking for what `body` names (its
/// `permissions`, its `repositories`): for a caller with no manager
/// [`Config`], such as the host agent's Git cache (#327). `http` is the
/// caller's client, with its user agent and trust roots; `api_url` the API's
/// base. Nothing is cached: the caller holds the token. An error never holds
/// the key, the JWT or the token.
pub async fn mint_installation_token(
    http: &reqwest::Client,
    api_url: &str,
    app_id: &str,
    private_key: &SecretString,
    installation_id: i64,
    body: &Value,
) -> Result<MintedToken> {
    let jwt = SecretString::from(app_jwt(app_id, private_key.expose_secret())?);
    let response = api_request(
        http,
        api_url,
        Method::POST,
        &format!("/app/installations/{installation_id}/access_tokens"),
        jwt.expose_secret(),
    )
    .json(body)
    .send()
    .await
    .map_err(reqwest::Error::without_url)?;
    drop(jwt);
    let status = response.status();
    if !status.is_success() {
        let details = response.text().await.unwrap_or_default();
        bail!(
            "GitHub API request failed ({status}): {}",
            details.chars().take(500).collect::<String>()
        );
    }
    let InstallationToken { token, expires_at } = response
        .json()
        .await
        .map_err(reqwest::Error::without_url)
        .context("invalid GitHub response")?;
    let token = SecretString::from(token);
    let expires_at = chrono::DateTime::parse_from_rfc3339(&expires_at)
        .context("GitHub gave the token an expiry that is not a time")?;
    let expires_at = u64::try_from(expires_at.timestamp())
        .ok()
        .and_then(|seconds| SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(seconds)))
        .context("GitHub gave the token an expiry before 1970")?;
    Ok(MintedToken { token, expires_at })
}

/// Whether `private_key` is one an App's JWT can be signed with: an RSA
/// private key in PEM form. An error never holds the key.
pub fn check_app_key(private_key: &SecretString) -> Result<()> {
    app_jwt("0", private_key.expose_secret())
        .map(drop)
        .map_err(|_| anyhow::anyhow!("it is not an RSA private key in PEM form"))
}

fn app_jwt(app_id: &str, private_key: &str) -> Result<String> {
    let now = chrono::Utc::now().timestamp();
    let claims = AppClaims {
        iat: now - 60,
        exp: now + 9 * 60,
        iss: app_id.to_owned(),
    };
    let key = EncodingKey::from_rsa_pem(private_key.as_bytes())?;
    Ok(encode(&Header::new(Algorithm::RS256), &claims, &key)?)
}

#[derive(Debug, Deserialize)]
pub struct GitHubUser {
    pub id: i64,
    pub login: String,
    pub name: Option<String>,
    pub email: Option<String>,
    pub avatar_url: String,
}

#[derive(Debug, Deserialize)]
pub struct InstallationPage {
    pub installations: Vec<GitHubInstallation>,
}

#[derive(Debug, Deserialize)]
pub struct GitHubInstallation {
    pub id: i64,
    pub account: Option<GitHubAccount>,
    pub target_type: String,
    pub repository_selection: String,
    #[serde(default)]
    pub permissions: Value,
    #[serde(default)]
    pub events: Vec<String>,
    pub suspended_at: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct GitHubApp {
    pub slug: String,
    pub owner: GitHubAppOwner,
}

#[derive(Debug, Deserialize)]
pub struct GitHubAppOwner {
    pub login: String,
    #[serde(rename = "type")]
    pub kind: String,
}

impl GitHubApp {
    /// Where the App's owner edits it on github.com.
    pub fn settings_url(&self) -> String {
        if self.owner.kind == "Organization" {
            format!(
                "https://github.com/organizations/{}/settings/apps/{}",
                self.owner.login, self.slug
            )
        } else {
            format!("https://github.com/settings/apps/{}", self.slug)
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct GitHubAccount {
    pub id: i64,
    pub login: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub avatar_url: String,
}

#[derive(Debug, Deserialize)]
pub struct GitHubOrganizationMembership {
    pub state: String,
    pub role: String,
}

#[derive(Debug, Deserialize)]
pub struct RepositoryPage {
    pub total_count: i64,
    pub repositories: Vec<GitHubRepository>,
}

#[derive(Debug, Deserialize)]
pub struct GitHubRepository {
    pub id: i64,
    pub name: String,
    pub full_name: String,
    pub private: bool,
    pub archived: bool,
    pub default_branch: String,
    pub html_url: String,
    pub updated_at: Option<String>,
    pub owner: GitHubOwner,
    pub permissions: Option<HashMap<String, bool>>,
}

#[derive(Debug, Deserialize)]
pub struct WorkflowJobPage {
    pub jobs: Vec<GitHubWorkflowJob>,
}

#[derive(Debug, Deserialize)]
pub struct GitHubWorkflowJob {
    pub id: i64,
    pub run_id: i64,
    /// Which attempt of the run the job belongs to; a re-run keeps the run id
    /// and gives each job a new id.
    #[serde(default)]
    pub run_attempt: Option<i64>,
    pub name: String,
    pub status: String,
    pub conclusion: Option<String>,
    pub runner_id: Option<i64>,
    pub runner_name: Option<String>,
    pub runner_group_id: Option<i64>,
    pub runner_group_name: Option<String>,
    #[serde(default)]
    pub labels: Vec<String>,
    pub html_url: String,
    pub started_at: Option<String>,
    pub completed_at: Option<String>,
    #[serde(default)]
    pub steps: Vec<GitHubWorkflowStep>,
}

#[derive(Debug, Deserialize)]
pub struct GitHubWorkflowStep {
    pub name: String,
    pub status: String,
    pub conclusion: Option<String>,
    pub number: i64,
    pub started_at: Option<String>,
    pub completed_at: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct WorkflowRunPage {
    pub workflow_runs: Vec<GitHubWorkflowRun>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct GitHubWorkflowRun {
    pub id: i64,
    pub workflow_id: Option<i64>,
    pub name: Option<String>,
    pub display_title: Option<String>,
    pub run_number: i64,
    pub run_attempt: i64,
    pub event: String,
    pub status: String,
    pub conclusion: Option<String>,
    pub head_branch: Option<String>,
    pub head_sha: String,
    pub actor: Option<WorkflowActor>,
    pub html_url: String,
    pub run_started_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct WorkflowActor {
    pub login: String,
}

#[derive(Debug, Deserialize)]
pub struct GitHubOwner {
    pub login: String,
}

#[derive(Clone, Copy)]
pub enum RunnerTarget<'a> {
    Repository { owner: &'a str, repository: &'a str },
    Organization { organization: &'a str },
}

#[derive(Serialize)]
pub struct JitRequest {
    pub name: String,
    pub runner_group_id: i64,
    pub labels: Vec<String>,
    pub work_folder: String,
}

#[derive(Deserialize)]
pub struct JitResponse {
    pub runner: JitRunner,
    pub encoded_jit_config: String,
}

#[derive(Debug, Deserialize)]
pub struct JitRunner {
    pub id: i64,
    pub name: String,
    pub status: String,
    pub busy: bool,
}

#[derive(Deserialize)]
pub struct RegistrationToken {
    pub token: String,
    pub expires_at: String,
}

#[derive(Deserialize)]
struct RunnerPage {
    runners: Vec<JitRunner>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct RunnerGroup {
    pub id: i64,
    pub name: String,
    pub visibility: String,
    #[serde(rename = "default")]
    pub is_default: bool,
}

#[derive(Deserialize)]
struct RunnerGroupPage {
    runner_groups: Vec<RunnerGroup>,
}

fn delete_failed<T>(status: StatusCode, details: &str) -> Result<T> {
    bail!(
        "GitHub API delete failed ({status}): {}",
        details.chars().take(500).collect::<String>()
    )
}
