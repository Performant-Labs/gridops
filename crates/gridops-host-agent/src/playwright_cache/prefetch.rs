//! The prefetch of the Playwright cache (#335), with `GRIDOPS_AGENT_PLAYWRIGHT_PREFETCH=on`: the
//! browsers of a new Playwright release are installed into the store before a job downloads them.
//!
//! A check asks the npm registry for the latest `playwright-core` version (the version only), then
//! asks Playwright itself which `<browser>-<revision>` folders that version pins: a
//! `npx --yes playwright@<version> install --dry-run <kinds>` in a hardened container of the
//! remembered GitHub runner image (the last one a GitHub Prepare or Start named). When the store
//! lacks one, the same image installs `<kinds>` into a fresh `prefetch/` child, which the harvest
//! stores (the only code that writes the store) and which is then removed. `<kinds>` are only those
//! the store already holds.
//!
//! A check runs at agent start, then once a day, and at once when a runner's own folder shows a
//! `<browser>-<revision>` folder the store lacks (a job downloading a revision), each new revision
//! once. No check runs while no runner image is known: right after an agent start the start-time
//! check waits, with no back-off, and runs at the first round after a GitHub Prepare or Start names
//! the image. One runs at a time; a failed one is retried no sooner than an hour later.
//!
//! This module needs no Docker: the decision, the registry read, the kinds, the containers'
//! arguments and the dry run's parser. The Docker side, running the containers, making the install
//! readable, the harvest and the removals, is [`crate::docker::prefetch_playwright_browsers`].

use std::{
    collections::HashSet,
    fmt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex as StdMutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result, bail, ensure};

use super::{PlaywrightCache, TARGET, VARIABLE, browser_name};
use crate::tree::{children, file_name, is_real_dir, shared_folder};

/// The npm registry the latest version is read from.
const REGISTRY: &str = "https://registry.npmjs.org";
/// The package whose `latest` version is prefetched. `playwright` is published at the same
/// version, and is what `npx` runs.
const PACKAGE: &str = "playwright-core";
/// The interval of the daily check when [`Prefetch::with_warm_interval`] does not set one.
const DAILY: Duration = Duration::from_hours(24);
/// After a failed check, how long until the next one: no check of any kind runs sooner.
const BACK_OFF: Duration = Duration::from_hours(1);
/// How often the loop in `main.rs` runs a round: how soon a runner downloading a revision the
/// store lacks is sighted.
pub const SIGHTING_INTERVAL: Duration = Duration::from_secs(30);
/// The most of the registry's answer that is read. The real `latest` document is a few KB.
const MAX_ANSWER_BYTES: usize = 1024 * 1024;
/// The longest a version may be, in bytes.
const MAX_VERSION_BYTES: usize = 64;
/// The container's `HOME` and working folder, so `npx` has a writable npm cache whatever the user:
/// the container's own `/tmp`, never a path of the host.
const CONTAINER_HOME: &str = "/tmp";
/// Each kind `playwright install` takes, and the store's browser names that make the store hold
/// it, in the order the kinds are asked for. `install chromium` also installs
/// `chromium_headless_shell` and `ffmpeg`. `ffmpeg`, and any name outside this table (such as
/// `chromium_tip_of_tree`), adds no kind.
const KINDS: [(&str, &[&str]); 3] = [
    ("chromium", &["chromium", "chromium_headless_shell"]),
    ("firefox", &["firefox"]),
    ("webkit", &["webkit"]),
];

/// Whether `GRIDOPS_AGENT_PLAYWRIGHT_PREFETCH` turns the prefetch on: only the exact value `on`
/// does. It needs the Playwright cache on; `main.rs` warns when it is not.
pub fn prefetch_enabled(value: Option<&str>) -> bool {
    value == Some("on")
}

/// The prefetch of one agent's Playwright cache. Clones share the decision state: whether a check
/// is running, the back-off, when the next daily check is due and the revisions already sighted.
#[derive(Clone)]
pub struct Prefetch {
    cache: PlaywrightCache,
    registry: String,
    daily: Duration,
    state: Arc<StdMutex<State>>,
}

/// What decides whether a round starts a check.
#[derive(Default)]
struct State {
    /// A check is running (single flight).
    running: bool,
    /// When the next check is due by time; `None` until the first, the start-time check.
    due: Option<Instant>,
    /// A round found no runner image to run a check in, and said so once: the start-time check
    /// waits for the image, without a back-off, and then names it as its reason.
    awaiting_image: bool,
    /// No check of any kind before this: the back-off after a failure.
    not_before: Option<Instant>,
    /// The `<browser>-<revision>` folders seen in runners' folders that the store lacked, each of
    /// which has triggered its one check. A name leaves the set once the store has it.
    sighted: HashSet<String>,
}

impl Prefetch {
    /// The prefetch into `cache`: a clone of the runtime's, so it shares the image the runtime's
    /// GitHub Prepares and Starts remember. Nothing runs until a round
    /// ([`crate::docker::prefetch_playwright_browsers`]).
    pub fn new(cache: PlaywrightCache) -> Self {
        Self {
            cache,
            registry: REGISTRY.to_owned(),
            daily: DAILY,
            state: Arc::new(StdMutex::new(State::default())),
        }
    }

    /// Another registry than `https://registry.npmjs.org`: the version is read at
    /// `{base_url}/playwright-core/latest`. Plain HTTP only on loopback. For tests.
    #[must_use]
    pub fn with_registry(mut self, base_url: impl Into<String>) -> Self {
        let base_url = base_url.into();
        base_url
            .trim_end_matches('/')
            .clone_into(&mut self.registry);
        self
    }

    /// The interval of the daily check (default 24 h). For tests.
    #[must_use]
    pub fn with_warm_interval(mut self, interval: Duration) -> Self {
        self.daily = interval;
        self
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// One round's decision. Looks in every runner's own folder for `<browser>-<revision>` folders
    /// the store lacks, complete or not (a mount point of an entry evicted while mounted is not
    /// lacked), and answers a check to run when one is due: the first
    /// round with a runner image known (at agent start, or once a GitHub Prepare or Start names
    /// the image), the daily check, or a revision sighted for the first time. Never while a check
    /// runs (of any clone), never during the back-off, and never while no runner image is known:
    /// that is no failure, so it sets no back-off, and it is logged once. Never waits.
    pub(crate) fn begin(&self) -> Option<Check> {
        let mut held = self.cache.store_names();
        held.extend(self.cache.evicted_names());
        let seen = self.cache.runner_revisions();
        let image_known = self.cache.image().is_some();
        let now = Instant::now();
        let mut state = self.state();
        state.sighted.retain(|name| !held.contains(name));
        let mut new: Vec<String> = seen
            .into_iter()
            .filter(|name| !held.contains(name) && !state.sighted.contains(name))
            .collect();
        new.sort();
        state.sighted.extend(new.iter().cloned());
        if state.running || state.not_before.is_some_and(|not_before| now < not_before) {
            return None;
        }
        if !image_known {
            if !state.awaiting_image {
                state.awaiting_image = true;
                drop(state);
                tracing::info!(
                    "Playwright cache: no runner image yet, so the prefetch check waits until a GitHub runner is prepared or started"
                );
            }
            return None;
        }
        let why = match state.due {
            None if state.awaiting_image => "the runner image is now known".to_owned(),
            None => "at agent start".to_owned(),
            Some(due) if now >= due => "daily".to_owned(),
            _ if !new.is_empty() => format!(
                "a runner is downloading {}, which the store lacks",
                new.join(", ")
            ),
            _ => return None,
        };
        state.running = true;
        drop(state);
        tracing::info!("Playwright cache: prefetch check ({why})");
        Some(Check {
            prefetch: self.clone(),
        })
    }
}

/// A running check: the one of its agent until it is finished or dropped.
pub(crate) struct Check {
    prefetch: Prefetch,
}

impl Check {
    pub(crate) fn cache(&self) -> &PlaywrightCache {
        &self.prefetch.cache
    }

    /// The image to run the prefetch in: the image the last GitHub Prepare or Start with the cache
    /// named. Never another one, never pulled.
    pub(crate) fn image(&self) -> Option<String> {
        self.cache().image()
    }

    /// The kinds to ask Playwright for: those the store holds a browser of, in a fixed order, each
    /// once. Empty when the store holds none (then nothing may run: a bare `playwright install`
    /// installs every default browser).
    pub(crate) fn kinds(&self) -> Vec<&'static str> {
        kinds_of(&self.cache().store_names())
    }

    /// Leftover `prefetch/` children, of a check an agent stopped in: to remove before this one.
    pub(crate) fn leftovers(&self) -> Vec<PathBuf> {
        children(&self.cache().prefetch_root())
    }

    /// A fresh `prefetch/` child (mode 0777, for the container's user), for this check's two runs.
    pub(crate) fn new_folder(&self) -> Result<PathBuf> {
        let root = self.cache().prefetch_root();
        let folder = root.join(uuid::Uuid::new_v4().to_string());
        shared_folder(&root, &folder)
            .with_context(|| format!("creating the prefetch folder {}", folder.display()))?;
        Ok(folder)
    }

    /// Of `pinned`, the folders the store lacks.
    pub(crate) fn lacking(&self, pinned: &[String]) -> Vec<String> {
        let held = self.cache().store_names();
        pinned
            .iter()
            .filter(|name| !held.contains(*name))
            .cloned()
            .collect()
    }

    /// The registry's latest `playwright-core` version, validated: an HTTPS GET (plain HTTP only on
    /// loopback) with a user agent, connect and total timeouts, no redirect, and an answer of at
    /// most 1 MiB.
    pub(crate) async fn latest_version(&self) -> Result<Version> {
        let base = &self.prefetch.registry;
        let url = url::Url::parse(&format!("{base}/{PACKAGE}/latest"))
            .with_context(|| format!("the registry address {base:?} is not a URL"))?;
        let loopback = matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
        ensure!(
            url.scheme() == "https" || (url.scheme() == "http" && loopback),
            "the registry address {base:?} is not HTTPS"
        );
        let client = reqwest::Client::builder()
            .user_agent(concat!("GridOps host agent/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .context("creating the registry client")?;
        let mut response = client
            .get(url.clone())
            .header(reqwest::header::ACCEPT, "application/json")
            .send()
            .await
            .with_context(|| format!("reading {url}"))?;
        let status = response.status();
        ensure!(
            status.is_success(),
            "the registry answered {status} for {url}"
        );
        let too_large =
            || format!("the registry's answer for {url} is over {MAX_ANSWER_BYTES} bytes");
        if response
            .content_length()
            .is_some_and(|length| length > MAX_ANSWER_BYTES as u64)
        {
            bail!(too_large());
        }
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .with_context(|| format!("reading {url}"))?
        {
            body.extend_from_slice(&chunk);
            ensure!(body.len() <= MAX_ANSWER_BYTES, too_large());
        }
        let document: serde_json::Value = serde_json::from_slice(&body)
            .with_context(|| format!("the registry's answer for {url} is not JSON"))?;
        let version = document
            .get("version")
            .and_then(serde_json::Value::as_str)
            .with_context(|| format!("the registry's answer for {url} names no version"))?;
        Version::parse(version)
    }

    /// Ends the check. After a success the next check is the daily one; after a failure, none runs
    /// for an hour, then the next is due.
    pub(crate) fn finish(self, succeeded: bool) {
        let now = Instant::now();
        let mut state = self.prefetch.state();
        if succeeded {
            state.due = Some(now + self.prefetch.daily);
            state.not_before = None;
        } else {
            state.due = Some(now + BACK_OFF);
            state.not_before = Some(now + BACK_OFF);
        }
    }
}

impl Drop for Check {
    /// A check that ends, or is dropped mid-way (the agent stopping), lets the next one run.
    fn drop(&mut self) {
        self.prefetch.state().running = false;
    }
}

/// A Playwright version from the registry, checked before it goes into a container's arguments:
/// at most 64 bytes, a digit first, then only ASCII letters, digits, `.`, `-` and `+` (no space,
/// no shell character, never an option).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Version(String);

impl Version {
    pub(crate) fn parse(version: &str) -> Result<Self> {
        ensure!(
            version.len() <= MAX_VERSION_BYTES
                && version.starts_with(|first: char| first.is_ascii_digit())
                && version
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'+')),
            "the registry named a malformed version {:?}",
            version.chars().take(MAX_VERSION_BYTES).collect::<String>()
        );
        Ok(Self(version.to_owned()))
    }
}

impl fmt::Display for Version {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// The kinds of a store holding `names` (see [`KINDS`]).
fn kinds_of(names: &HashSet<String>) -> Vec<&'static str> {
    KINDS
        .iter()
        .filter(|(_, browsers)| {
            names.iter().any(|name| {
                name.split_once('-')
                    .is_some_and(|(browser, _)| browsers.contains(&browser))
            })
        })
        .map(|(kind, _)| *kind)
        .collect()
}

/// What `docker run` gives a prefetch container, from its mount to its program's arguments: the
/// check's `folder` bind-mounted read-write at `/gridops-playwright` and named by
/// `PLAYWRIGHT_BROWSERS_PATH`, `HOME` and the working folder in the container's own `/tmp`, then
/// `image`, then `--yes playwright@<version> install [--dry-run] <kinds>`, each a separate
/// argument (never through a shell). The program (`npx`, as the entrypoint), the name and the
/// hardening come from the Docker side.
pub(crate) fn prefetch_args(
    folder: &Path,
    image: &str,
    version: &Version,
    kinds: &[&str],
    dry_run: bool,
) -> Vec<String> {
    let mut args = vec![
        "--mount".into(),
        format!("type=bind,source={},target={TARGET}", folder.display()),
        "-e".into(),
        format!("{VARIABLE}={TARGET}"),
        "-e".into(),
        format!("HOME={CONTAINER_HOME}"),
        "--workdir".into(),
        CONTAINER_HOME.into(),
        image.into(),
        "--yes".into(),
        format!("playwright@{version}"),
        "install".into(),
    ];
    if dry_run {
        args.push("--dry-run".into());
    }
    args.extend(kinds.iter().map(|kind| (*kind).to_owned()));
    args
}

/// The `<browser>-<revision>` folders Playwright's dry run names, from its `Install location:`
/// lines (playwright-core 1.63.0): only a location that is a folder directly in
/// `/gridops-playwright` with a name the store takes. Names are compared, never made into a path.
/// An output that names none is an error, never "nothing is missing": Playwright may have changed
/// its output.
pub(crate) fn pinned_folders(output: &str) -> Result<Vec<String>> {
    let prefix = format!("{TARGET}/");
    let mut names: Vec<String> = output
        .lines()
        .filter_map(|line| line.trim().strip_prefix("Install location:"))
        .filter_map(|location| location.trim().strip_prefix(&prefix))
        .filter(|name| browser_name(name))
        .map(str::to_owned)
        .collect();
    names.sort();
    names.dedup();
    if names.is_empty() {
        let excerpt: String = output.chars().take(400).collect();
        bail!("Playwright's dry run named no browser folder in {TARGET}; it printed {excerpt:?}");
    }
    Ok(names)
}

/// The prefetch's side of the cache.
impl PlaywrightCache {
    /// `<playwright-cache>/prefetch`, whose direct children are prefetch checks' own folders.
    pub(crate) fn prefetch_root(&self) -> PathBuf {
        self.root.join("prefetch")
    }

    /// The names of the folders in the store.
    fn store_names(&self) -> HashSet<String> {
        self.store_entries()
            .into_iter()
            .map(|entry| entry.name)
            .collect()
    }

    /// The names of the entries evicted while a runner may still mount them (#357): the empty
    /// mount point Docker made for one in a runner's own folder is no download.
    fn evicted_names(&self) -> HashSet<String> {
        self.evictions()
            .into_iter()
            .map(|eviction| eviction.name)
            .collect()
    }

    /// Every `<browser>-<revision>` name in a runner's own folder (complete or not): the folders
    /// the runners' jobs have, or are downloading. Links are never followed.
    fn runner_revisions(&self) -> HashSet<String> {
        children(&self.runners_root())
            .into_iter()
            .filter(|folder| is_real_dir(folder))
            .flat_map(|folder| children(&folder))
            .filter_map(|install| file_name(&install))
            .filter(|name| browser_name(name))
            .collect()
    }
}
