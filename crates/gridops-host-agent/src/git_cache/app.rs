//! The GitHub App the warm-up may read private repositories with (#327).
//!
//! Optional: without the App's three settings ([`app_settings`]) the
//! warm-up uses no credential and warms public repositories only, as it did
//! before. With them, the agent mints a token of the App's one installation
//! that may only read contents (`contents: read`, asked for on every mint,
//! whatever the App itself is granted), and holds it in memory only
//! ([`Token`]).
//!
//! - **Only the warm-up has it.** [`super::start`] gives the holder to the
//!   warm-up and to nothing else: not the store, not the proxy that answers
//!   jobs. A job's own `Authorization` still decides what the job may read.
//! - **Never stored.** The key is read once, at start, from a file outside
//!   the state directory; the token never leaves memory. A warm-up passes it
//!   on as the header `actions/checkout` sends, `Basic` and
//!   `x-access-token:<token>`, to its listing (a sensitive header) and to its
//!   `git fetch` (through that one command's environment), as a job's header
//!   is passed. No URL, file, mirror config, argument or log line holds it.
//! - **Renewed before it expires**: on demand, when a warm-up needs it and
//!   less than [`RENEW_BEFORE`] of it is left; one mint at a time, so the
//!   warm-ups of several mirrors share one token; each mint bounded by
//!   [`MINT_TIMEOUT`]. A mint that fails is a failed warm-up, which backs
//!   off; the warm-up never goes to GitHub without the token instead.

use std::{
    path::Path,
    time::{Duration, Instant, SystemTime},
};

use anyhow::{Context as _, Result};
use base64::Engine as _;
use secrecy::{ExposeSecret as _, SecretString};
use tokio::sync::Mutex;

use super::connect;

/// The App's settings, as `docs/fleet-agent.md` documents them.
const APP_ID_SETTING: &str = "GRIDOPS_AGENT_GIT_CACHE_APP_ID";
const INSTALLATION_SETTING: &str = "GRIDOPS_AGENT_GIT_CACHE_APP_INSTALLATION_ID";
const KEY_FILE_SETTING: &str = "GRIDOPS_AGENT_GIT_CACHE_APP_KEY_FILE";
/// What the cache does without the App, for a warning.
const WITHOUT: &str = "the Git cache warms public repositories only";
/// A token with less than this left is renewed before it is used, as the
/// manager renews its own installation tokens.
const RENEW_BEFORE: Duration = Duration::from_mins(5);
/// The longest a mint may take.
const MINT_TIMEOUT: Duration = Duration::from_secs(60);
/// The user agent of the mint, which GitHub's API requires.
const MINT_AGENT: &str = concat!("gridops-git-cache/", env!("CARGO_PKG_VERSION"));

/// A GitHub App's id, its installation's and its key, from the settings
/// ([`app_settings`]). Opaque, and with no `Debug`: it holds the key.
pub struct App {
    id: String,
    installation: i64,
    key: SecretString,
}

impl App {
    /// The App's id and its installation's, for a log line.
    fn describe(&self) -> String {
        format!("GitHub App {}, installation {}", self.id, self.installation)
    }
}

/// The App the warm-up reads private repositories with, from the settings
/// `GRIDOPS_AGENT_GIT_CACHE_APP_ID`, `…_APP_INSTALLATION_ID` and
/// `…_APP_KEY_FILE` (the path of the App's private key, PEM), each `None`
/// when unset. All or nothing: none set (or each blank) is no App, and
/// nothing is logged; all set, both ids whole numbers and the file an RSA
/// private key, is the App, the key read now and held in memory. Anything
/// else is no App and a warning naming the setting at fault, never what the
/// key file holds. It never stops the agent.
pub fn app_settings(
    app_id: Option<&str>,
    installation_id: Option<&str>,
    key_file: Option<&str>,
) -> Option<App> {
    let given = |value: Option<&str>| {
        value
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    let settings = [
        (APP_ID_SETTING, given(app_id)),
        (INSTALLATION_SETTING, given(installation_id)),
        (KEY_FILE_SETTING, given(key_file)),
    ];
    let unset: Vec<&str> = settings
        .iter()
        .filter(|(_, value)| value.is_none())
        .map(|(name, _)| *name)
        .collect();
    let [(_, Some(id)), (_, Some(installation)), (_, Some(key_file))] = settings else {
        if unset.len() < settings.len() {
            tracing::warn!(
                "the GitHub App settings are all or nothing, and {} is not set; {WITHOUT}",
                unset.join(" and ")
            );
        }
        return None;
    };
    if id.parse::<u64>().is_err() {
        tracing::warn!("{APP_ID_SETTING}={id:?} is not a whole number; {WITHOUT}");
        return None;
    }
    let Some(installation) = installation
        .parse::<u64>()
        .ok()
        .and_then(|installation| i64::try_from(installation).ok())
    else {
        tracing::warn!("{INSTALLATION_SETTING}={installation:?} is not a whole number; {WITHOUT}");
        return None;
    };
    let key = match std::fs::read_to_string(&key_file) {
        Ok(key) => SecretString::from(key),
        Err(error) => {
            tracing::warn!(
                "{KEY_FILE_SETTING}={key_file:?}: cannot read the App's key ({}); {WITHOUT}",
                error.kind()
            );
            return None;
        }
    };
    if let Err(error) = gridops_core::github::check_app_key(&key) {
        tracing::warn!("{KEY_FILE_SETTING}={key_file:?}: {error}; {WITHOUT}");
        return None;
    }
    Some(App {
        id,
        installation,
        key,
    })
}

/// The App's token, as the warm-up uses it: minted on demand, held in
/// memory, renewed before it expires. Only the warm-up holds one. No
/// `Debug`.
pub(super) struct Token {
    app: App,
    /// The API's base, `https://api.github.com` in production.
    api: String,
    client: reqwest::Client,
    /// The header value of the current token, and when it expires. Held
    /// across a mint, so one mint runs at a time.
    current: Mutex<Option<(SecretString, Instant)>>,
}

impl Token {
    /// The holder of `app`'s token, minted at `api`, trusting `ca_file`'s
    /// roots instead of the system's when given, as the proxy does. A
    /// connection not set up within `connect_bound` is given up (#401).
    pub(super) fn new(
        app: App,
        api: &str,
        ca_file: Option<&Path>,
        connect_bound: Duration,
    ) -> Result<Self> {
        let mut client = reqwest::Client::builder()
            .user_agent(MINT_AGENT)
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(connect_bound);
        if let Some(ca_file) = ca_file {
            let pem = std::fs::read(ca_file)
                .with_context(|| format!("cannot read {}", ca_file.display()))?;
            client = client.tls_certs_only(reqwest::Certificate::from_pem_bundle(&pem)?);
        }
        Ok(Self {
            app,
            api: api.trim_end_matches('/').to_owned(),
            client: client.build()?,
            current: Mutex::new(None),
        })
    }

    /// The App's id and its installation's, for a log line.
    pub(super) fn describe(&self) -> String {
        self.app.describe()
    }

    /// The whole `Authorization` value of the App's token, `Basic` and
    /// `x-access-token:<token>` in base64, for one warm-up: the token held,
    /// or, when there is none or less than [`RENEW_BEFORE`] of it is left, a
    /// new one, minted within [`MINT_TIMEOUT`]. A mint that got no connection
    /// is asked for again on a new one ([`connect::retried`]).
    pub(super) async fn header(&self) -> Result<SecretString> {
        let mut current = self.current.lock().await;
        if let Some((header, expires)) = current.as_ref()
            && expires.saturating_duration_since(Instant::now()) > RENEW_BEFORE
        {
            return Ok(header.clone());
        }
        *current = None;
        let asked = serde_json::json!({ "permissions": { "contents": "read" } });
        let minting = connect::retried(
            || {
                gridops_core::github::mint_installation_token(
                    &self.client,
                    &self.api,
                    &self.app.id,
                    &self.app.key,
                    self.app.installation,
                    &asked,
                )
            },
            |error: &anyhow::Error| {
                error
                    .downcast_ref::<reqwest::Error>()
                    .is_some_and(reqwest::Error::is_connect)
            },
        );
        let minted = tokio::time::timeout(MINT_TIMEOUT, minting)
            .await
            .map_err(|_| anyhow::anyhow!("GitHub minted no App token within {MINT_TIMEOUT:?}"))?
            .context("cannot mint the GitHub App's token")?;
        let left = minted
            .expires_at
            .duration_since(SystemTime::now())
            .unwrap_or_default();
        let header = SecretString::from(format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD
                .encode(format!("x-access-token:{}", minted.token.expose_secret()))
        ));
        *current = Some((header.clone(), Instant::now() + left));
        tracing::debug!(
            "Git cache: minted a token of {} for warm-ups, for {}s",
            self.app.describe(),
            left.as_secs()
        );
        Ok(header)
    }
}
