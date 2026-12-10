//! The verified runner cache (#299), under `<state dir>/runner-cache`: the action archives a GitHub
//! runner reads instead of downloading each action (`ACTIONS_RUNNER_ACTION_ARCHIVE_CACHE`), a store
//! of tool versions copied into each runner's own tool cache (`RUNNER_TOOL_CACHE`), and the hourly
//! verify-and-prune pass over both.
//!
//! The rule for every entry: it is checked against a SHA-256 recorded when it was made, and one
//! that does not match is evicted, so a job never runs on unverified content and never fails over
//! a damaged cache (the runner then downloads what it needs itself).
//!
//! - `actions/<owner>_<repo>/<sha>.tar.gz`, beside it `<sha>.tar.gz.sha256` (the archive's
//!   SHA-256, the first token) and `<sha>.tar.gz.used` (its mtime is the archive's last use). An
//!   archive is built with git from exactly the commit a runner looked up
//!   ([`RunnerCache::build_archive`]); which ones a runner looked up comes from its worker log
//!   ([`parse_worker_log`]).
//! - `tools/store/<tool>/<version>/<arch>/`, beside it the manifest `<arch>.sha256`: one line per
//!   folder, file (its mode and SHA-256) and link (the SHA-256 of its target), sorted by path,
//!   after a first line holding the SHA-256 of those lines. Its mtime is when it was harvested.
//! - `tools/runners/<environment>/`: one runner's own tool cache, filled in Prepare with verified
//!   copies and harvested into the store at Cleanup.
//! - `staging/` and `removing/`: the agent's own work in progress, never counted or mounted.
//!
//! This module needs no Docker. The Docker side (the mounts at Start, reading the worker log and
//! harvesting at Cleanup, listing the containers for the hourly pass) is in [`crate::docker`].

use std::{
    collections::{BTreeMap, HashSet, VecDeque},
    ffi::OsStr,
    fmt::Write as _,
    fs,
    io::{self, Read as _, Write as _},
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex as StdMutex, PoisonError},
    time::{Duration, SystemTime},
};

use anyhow::{Context as _, Result};
use gridops_core::fleet::ids::PreparedEnvironmentId;
use sha2::{Digest as _, Sha256};
use tokio::sync::{Mutex, OwnedMutexGuard};

use crate::tree::{is_real_dir, link_out_of, remove_tree, remove_tree_blocking};

/// The cache's folder in the state directory.
const FOLDER: &str = "runner-cache";
/// The limit when `GRIDOPS_AGENT_RUNNER_CACHE_MAX_GB` is not set.
pub const DEFAULT_MAX_GB: u64 = 10;
/// Bytes in one GB of `GRIDOPS_AGENT_RUNNER_CACHE_MAX_GB`.
pub const BYTES_PER_GB: u64 = 1024 * 1024 * 1024;
/// Where a runner sees the action archives, read-only.
const ACTIONS_TARGET: &str = "/gridops-runner-cache/actions";
/// Where a runner that does not share the Docker socket sees its own tool cache.
const TOOLS_TARGET: &str = "/gridops-runner-cache/tools";
/// The only upstream of action archives in production.
const GITHUB: &str = "https://github.com";
/// An archive not used for this long is evicted.
const UNUSED_AFTER: Duration = Duration::from_hours(14 * 24);
/// A tool-store entry is evicted this long after it was harvested.
const TOOL_EXPIRES_AFTER: Duration = Duration::from_hours(30 * 24);
/// A runner's tool folder with no container is removed once it is this old.
const ORPHAN_AFTER: Duration = Duration::from_hours(1);
/// Staging older than this is left by a crash, not by work in progress.
const STAGING_STALE_AFTER: Duration = Duration::from_hours(2);
/// The longest one action's `git fetch` may take: the machines this is for have a slow uplink.
const FETCH_TIMEOUT: Duration = Duration::from_mins(30);
/// The longest any other `git` command of an archive build may take.
const GIT_TIMEOUT: Duration = Duration::from_mins(2);
/// At most this many archives wait to be built; more are dropped and come back with a later log.
const MAX_QUEUED: usize = 32;
/// The most of a runner's worker logs, all together, that Cleanup reads.
const MAX_LOG_BYTES: u64 = 64 * 1024 * 1024;
/// The most `Worker_*.log` files Cleanup reads from one runner (an ephemeral runner writes one).
const MAX_WORKER_LOGS: usize = 16;
/// The most distinct actions Cleanup takes from one runner's worker logs; the rest are ignored. A
/// real job names tens; the logs are job-controlled, so the list is bounded.
pub const MAX_WORKER_LOG_ACTIONS: usize = 256;
/// What precedes `<owner>/<repo>@<sha>` in the worker's trace of an archive-cache lookup
/// (actions/runner `ActionManager.cs`, `DownloadRepositoryActionAsync`).
const LOOKUP_START: &str = "] Check if action archive '";
/// What follows it.
const LOOKUP_END: &str = "' already exists in cache directory '";

/// Whether `GRIDOPS_AGENT_RUNNER_CACHE` turns the cache on: only the exact value `on` does. Unset
/// or anything else leaves runner containers exactly as they are without it.
pub fn enabled(value: Option<&str>) -> bool {
    value == Some("on")
}

/// An action at one commit, as the runner names it in its archive cache.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ActionRef {
    pub owner: String,
    pub repo: String,
    pub sha: String,
}

impl ActionRef {
    /// The action when the owner and repository are in GitHub's character set (the Git cache's
    /// own check, [`crate::git_cache::mirror_path`]: no `/`, no `..`) and the SHA is exactly 40
    /// lowercase hex characters. Nothing else ever becomes a path or a URL.
    fn checked(owner: &str, repo: &str, sha: &str) -> Option<Self> {
        let sha_ok = sha.len() == 40
            && sha
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
        (sha_ok && crate::git_cache::mirror_path(Path::new("/"), owner, repo).is_some()).then(
            || Self {
                owner: owner.to_owned(),
                repo: repo.to_owned(),
                sha: sha.to_owned(),
            },
        )
    }

    /// This action, checked again: a caller may have built it by hand.
    fn valid(&self) -> Option<Self> {
        Self::checked(&self.owner, &self.repo, &self.sha)
    }

    fn name(&self) -> String {
        format!("{}/{}@{}", self.owner, self.repo, self.sha)
    }
}

/// Every action the runner looked up in its archive cache, in the order of its worker log
/// (`_diag/Worker_*.log`), from the Info trace it writes on every lookup, hit or miss:
/// `[<time> INFO ActionManager] Check if action archive '<owner>/<repo>@<sha>' already exists in
/// cache directory '<dir>'`. The trace names the resolved repository, the one the archive's path
/// is built from, and covers actions nested in composite actions. A line naming no action, an
/// invalid owner or repository, or a malformed SHA is dropped. The same action may appear twice.
pub fn parse_worker_log(log: &str) -> Vec<ActionRef> {
    log.lines().filter_map(parse_lookup).collect()
}

fn parse_lookup(line: &str) -> Option<ActionRef> {
    let (_, rest) = line.split_once(LOOKUP_START)?;
    let (action, _) = rest.split_once(LOOKUP_END)?;
    let (name, sha) = action.rsplit_once('@')?;
    let (owner, repo) = name.split_once('/')?;
    ActionRef::checked(owner, repo, sha)
}

/// One part of what the cache gives a runner container.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mount {
    /// The action archives, read-only, with `ACTIONS_RUNNER_ACTION_ARCHIVE_CACHE`.
    Archives,
    /// The runner's own tool folder, with `RUNNER_TOOL_CACHE` and `AGENT_TOOLSDIRECTORY`.
    Tools,
}

/// The parts a runner gets: a runner sharing the Docker socket (`shared`) already keeps its tool
/// cache in `<work folder>/_tool`, so it gets the archives only. The one place this is decided,
/// for both [`RunnerCache::runner_args`] and Start.
fn mounts(shared: bool) -> &'static [Mount] {
    if shared {
        &[Mount::Archives]
    } else {
        &[Mount::Archives, Mount::Tools]
    }
}

/// Where Cleanup finds a runner's worker log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkerLog {
    /// A runner sharing the Docker socket runs from its runner root, a host folder, and writes its
    /// `_diag` beside its own `bin`: this `_diag`.
    Host(PathBuf),
    /// Any other runner writes it in the image's working directory, inside the container.
    Container,
}

/// What Cleanup reads from a runner for the cache: its tool cache to harvest, and its worker log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CleanupSources {
    /// The folder holding `<tool>/<version>/<arch>`, when the runner had one the agent gave it.
    pub tool_cache: Option<PathBuf>,
    pub worker_log: WorkerLog,
}

/// Picks [`CleanupSources`] from the sources of a runner container's mounts. A runner sharing the
/// socket has a work folder (a direct child of `work_root`) whose `_tool` is its tool cache, and a
/// runner root (a direct child of `runners_root`) whose `_diag` holds its log. Any other runner
/// has its own tool folder, a direct child of `<runner_cache_root>/tools/runners`, and its log in
/// the container. The roots are parameters so tests can use their own.
pub fn cleanup_sources(
    mounts: &[&str],
    work_root: &Path,
    runners_root: &Path,
    runner_cache_root: &Path,
) -> CleanupSources {
    let child_of = |root: &Path| {
        mounts
            .iter()
            .map(|mount| Path::new(mount.trim()))
            .find(|mount| is_direct_child(mount, root))
            .map(Path::to_path_buf)
    };
    let tools_root = runner_tools_root(runner_cache_root);
    CleanupSources {
        tool_cache: child_of(work_root)
            .map(|work| work.join("_tool"))
            .or_else(|| child_of(&tools_root)),
        worker_log: child_of(runners_root).map_or(WorkerLog::Container, |root| {
            WorkerLog::Host(root.join("_diag"))
        }),
    }
}

/// Whether `path` is one plain name inside `root` (never `root` itself, `..` or deeper).
pub(crate) fn is_direct_child(path: &Path, root: &Path) -> bool {
    path.parent() == Some(root)
        && matches!(path.components().next_back(), Some(Component::Normal(_)))
}

fn runner_tools_root(root: &Path) -> PathBuf {
    root.join("tools").join("runners")
}

/// Why an entry left the cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reason {
    /// Its content does not match what was recorded, or could not be read.
    HashMismatch,
    /// Nothing was recorded for it.
    NoManifest,
    /// An archive no runner looked up for [`UNUSED_AFTER`].
    Unused,
    /// An archive with no `.used`, built [`UNUSED_AFTER`] ago, or a tool harvested
    /// [`TOOL_EXPIRES_AFTER`] ago.
    Expired,
    /// The cache was over its limit.
    OverCap,
}

impl Reason {
    const fn as_str(self) -> &'static str {
        match self {
            Self::HashMismatch => "hash-mismatch",
            Self::NoManifest => "no-manifest",
            Self::Unused => "unused",
            Self::Expired => "expired",
            Self::OverCap => "over-cap",
        }
    }
}

/// What one hourly pass did, logged as its summary line.
#[derive(Debug, Default)]
pub(crate) struct PassSummary {
    pub(crate) evicted: usize,
    pub(crate) freed_bytes: u64,
    pub(crate) runner_folders_removed: usize,
    pub(crate) used_bytes: u64,
}

impl PassSummary {
    fn add(&mut self, bytes: u64) {
        self.evicted += 1;
        self.freed_bytes = self.freed_bytes.saturating_add(bytes);
    }
}

/// The archives waiting for the background builder.
#[derive(Default)]
struct Queue {
    pending: VecDeque<ActionRef>,
    /// Pending or being built, so one action is queued once.
    known: HashSet<ActionRef>,
    /// Whether a builder task is running.
    working: bool,
}

/// An archive and its two companions.
struct Archive {
    path: PathBuf,
    record: PathBuf,
    used: PathBuf,
}

impl Archive {
    fn at(path: PathBuf) -> Self {
        Self {
            record: with_suffix(&path, ".sha256"),
            used: with_suffix(&path, ".used"),
            path,
        }
    }

    fn bytes(&self) -> u64 {
        [&self.path, &self.record, &self.used]
            .iter()
            .filter_map(|path| fs::symlink_metadata(path).ok())
            .filter(fs::Metadata::is_file)
            .map(|metadata| metadata.len())
            .sum()
    }

    /// When a runner last looked it up: its `.used`, else when it was built (its record, else the
    /// archive). `None` when nothing of it is there.
    fn last_use(&self) -> Option<(SystemTime, bool)> {
        if let Ok(used) = modified(&self.used) {
            return Some((used, true));
        }
        modified(&self.record)
            .or_else(|_| modified(&self.path))
            .ok()
            .map(|built| (built, false))
    }

    fn remove(&self) {
        for path in [&self.path, &self.record, &self.used] {
            let _ = fs::remove_file(path);
        }
    }
}

/// A tool-store entry and its manifest.
struct StoreEntry {
    name: String,
    tool: String,
    version: String,
    arch: String,
    dir: PathBuf,
    manifest: PathBuf,
}

impl StoreEntry {
    fn bytes(&self) -> u64 {
        tree_bytes(&self.dir).saturating_add(
            fs::symlink_metadata(&self.manifest)
                .ok()
                .filter(fs::Metadata::is_file)
                .map_or(0, |metadata| metadata.len()),
        )
    }

    fn remove(&self) {
        let _ = remove_tree_blocking(&self.dir);
        let _ = fs::remove_file(&self.manifest);
    }
}

/// The runner cache of one agent. Clones share everything: the lock, the queue of archives to
/// build and the image of the last runner that got the cache.
#[derive(Clone)]
pub struct RunnerCache {
    root: PathBuf,
    max_bytes: u64,
    upstream: String,
    /// Held per entry while it is verified, evicted, copied or put in place, around Start's
    /// "create the runner's folders, then `docker create`", and while the hourly pass lists the
    /// containers and moves stale runner folders aside. Never across a whole re-hash, so a Start
    /// waits for one entry at most.
    lock: Arc<Mutex<()>>,
    /// The image of the last GitHub runner started with the cache: a throwaway container from it
    /// removes what a root job left in a runner's folder.
    image: Arc<StdMutex<Option<String>>>,
    queue: Arc<StdMutex<Queue>>,
}

impl RunnerCache {
    /// The cache at `<state_dir>/runner-cache`, pruned above `max_bytes` of archives and stored
    /// tools. Nothing is created until it is used, and no task is started until an archive is
    /// queued, so this needs no Tokio runtime.
    pub fn new(state_dir: PathBuf, max_bytes: u64) -> Self {
        Self {
            root: {
                let mut root = state_dir;
                root.push(FOLDER);
                root
            },
            max_bytes,
            upstream: GITHUB.to_owned(),
            lock: Arc::new(Mutex::new(())),
            image: Arc::new(StdMutex::new(None)),
            queue: Arc::new(StdMutex::new(Queue::default())),
        }
    }

    /// Another upstream for action archives than `https://github.com`: an archive of
    /// `<owner>/<repo>` is fetched from `<base>/<owner>/<repo>.git`. For tests.
    #[must_use]
    pub fn with_upstream(mut self, mut base: String) -> Self {
        base.truncate(base.trim_end_matches('/').len());
        self.upstream = base;
        self
    }

    /// `<state dir>/runner-cache`.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The limit above which the hourly pass evicts.
    pub fn max_bytes(&self) -> u64 {
        self.max_bytes
    }

    fn actions(&self) -> PathBuf {
        self.root.join("actions")
    }

    fn store(&self) -> PathBuf {
        self.root.join("tools").join("store")
    }

    /// `<runner-cache>/tools/runners`, whose direct children are runners' own tool folders.
    pub(crate) fn runner_tools_root(&self) -> PathBuf {
        runner_tools_root(&self.root)
    }

    fn runner_tools(&self, environment: PreparedEnvironmentId) -> PathBuf {
        self.runner_tools_root().join(environment.to_string())
    }

    fn staging(&self) -> PathBuf {
        self.root.join("staging")
    }

    fn removing(&self) -> PathBuf {
        self.root.join("removing")
    }

    /// What `docker create` gives a GitHub runner, as adjacent flag/value pairs: the action
    /// archives read-only at `/gridops-runner-cache/actions` with
    /// `ACTIONS_RUNNER_ACTION_ARCHIVE_CACHE`, and, unless the runner shares the Docker socket
    /// (`shared`: its tool cache is already `<work folder>/_tool`), its own tool folder
    /// read-write at `/gridops-runner-cache/tools` with `RUNNER_TOOL_CACHE` and
    /// `AGENT_TOOLSDIRECTORY`. Every mount uses `--mount`, so the daemon never creates a missing
    /// source as root.
    /// Start builds its arguments from the same decision, dropping a part it could not set up.
    pub fn runner_args(&self, environment: PreparedEnvironmentId, shared: bool) -> Vec<String> {
        mounts(shared)
            .iter()
            .flat_map(|&mount| self.mount_args(mount, environment))
            .collect()
    }

    fn mount_args(&self, mount: Mount, environment: PreparedEnvironmentId) -> Vec<String> {
        match mount {
            Mount::Archives => self.archive_args(),
            Mount::Tools => self.tool_args(environment),
        }
    }

    fn archive_args(&self) -> Vec<String> {
        vec![
            "--mount".into(),
            format!(
                "type=bind,source={},target={ACTIONS_TARGET},readonly",
                self.actions().display()
            ),
            "-e".into(),
            format!("ACTIONS_RUNNER_ACTION_ARCHIVE_CACHE={ACTIONS_TARGET}"),
        ]
    }

    fn tool_args(&self, environment: PreparedEnvironmentId) -> Vec<String> {
        vec![
            "--mount".into(),
            format!(
                "type=bind,source={},target={TOOLS_TARGET}",
                self.runner_tools(environment).display()
            ),
            "-e".into(),
            format!("RUNNER_TOOL_CACHE={TOOLS_TARGET}"),
            "-e".into(),
            format!("AGENT_TOOLSDIRECTORY={TOOLS_TARGET}"),
        ]
    }

    /// The cache's lock (see the field), owned so a caller can hold it across `docker create`.
    pub(crate) async fn lock(&self) -> OwnedMutexGuard<()> {
        Arc::clone(&self.lock).lock_owned().await
    }

    /// Remembers the image of a runner started with the cache.
    pub(crate) fn remember_image(&self, image: &str) {
        *self.image.lock().unwrap_or_else(PoisonError::into_inner) = Some(image.to_owned());
    }

    /// The image of the last runner started with the cache, if one was.
    pub(crate) fn image(&self) -> Option<String> {
        self.image
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// A fresh, empty folder `staging/<kind>-<id>` for the agent's own work in progress.
    pub(crate) fn new_staging(&self, kind: &str) -> io::Result<PathBuf> {
        fs::create_dir_all(self.staging())?;
        let folder = self
            .staging()
            .join(format!("{kind}-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir(&folder)?;
        Ok(folder)
    }
}

/// Action archives.
impl RunnerCache {
    fn archive_path(&self, action: &ActionRef) -> PathBuf {
        self.actions()
            .join(format!("{}_{}", action.owner, action.repo))
            .join(format!("{}.tar.gz", action.sha))
    }

    /// Builds the archive of `action` from its upstream, so its content is verified by
    /// construction: `git fetch --depth=1 <upstream>/<owner>/<repo>.git <sha>` into a scratch bare
    /// repository (anonymously: a private action fails and is skipped), which checks every object
    /// against its hash and the commit against `<sha>`; then `git archive --format=tar.gz
    /// --prefix=<owner>-<repo>-<sha>/ <sha>`, the layout of GitHub's tarball. Its SHA-256 is
    /// recorded in `<sha>.tar.gz.sha256`, its `.used` written, and both renamed into place. A
    /// failure leaves nothing behind. An archive already in place is left as it is.
    pub async fn build_archive(&self, action: &ActionRef) -> Result<PathBuf> {
        let action = action
            .valid()
            .with_context(|| format!("{} is not an action that can be cached", action.name()))?;
        let archive = Archive::at(self.archive_path(&action));
        if archive.path.is_file() && archive.record.is_file() {
            return Ok(archive.path);
        }
        let staging = self.new_staging("build").with_context(|| {
            format!("creating a staging folder in {}", self.staging().display())
        })?;
        let built = self.build_in(&action, &staging, &archive).await;
        let _ = remove_tree(&staging).await;
        built.map(|()| archive.path)
    }

    async fn build_in(&self, action: &ActionRef, staging: &Path, archive: &Archive) -> Result<()> {
        let repository = staging.join("repo.git");
        let git_dir = repository.as_os_str();
        let url = format!("{}/{}/{}.git", self.upstream, action.owner, action.repo);
        let commit = format!("{}^{{commit}}", action.sha);
        let prefix = format!("--prefix={}-{}-{}/", action.owner, action.repo, action.sha);
        let file = staging.join("archive.tar.gz");
        let mut output = OsStr::new("--output=").to_os_string();
        output.push(&file);
        let os = OsStr::new;
        git(&[os("init"), os("--bare"), os("-q"), git_dir], GIT_TIMEOUT).await?;
        git(
            &[
                os("--git-dir"),
                git_dir,
                os("fetch"),
                os("--depth=1"),
                os("--no-tags"),
                os("--quiet"),
                os(&url),
                os(&action.sha),
            ],
            FETCH_TIMEOUT,
        )
        .await
        .with_context(|| format!("fetching {} from {url}", action.name()))?;
        let resolved = git(
            &[
                os("--git-dir"),
                git_dir,
                os("rev-parse"),
                os("--verify"),
                os(&commit),
            ],
            GIT_TIMEOUT,
        )
        .await?;
        anyhow::ensure!(
            resolved.trim() == action.sha,
            "the upstream answered {} for {}",
            resolved.trim(),
            action.name()
        );
        git(
            &[
                os("--git-dir"),
                git_dir,
                os("archive"),
                os("--format=tar.gz"),
                os(&prefix),
                output.as_os_str(),
                os(&action.sha),
            ],
            GIT_TIMEOUT,
        )
        .await?;
        let hashed = file.clone();
        let digest = tokio::task::spawn_blocking(move || hash_file(&hashed)).await??;
        let record = staging.join("archive.sha256");
        fs::write(&record, format!("{digest}  {}.tar.gz\n", action.sha))?;
        let _held = self.lock().await;
        if let Some(folder) = archive.path.parent() {
            fs::create_dir_all(folder)?;
        }
        fs::rename(&file, &archive.path)?;
        fs::rename(&record, &archive.record)?;
        touch(&archive.used)?;
        tracing::info!(
            "Runner cache: built the action archive {} ({digest})",
            archive.path.display()
        );
        Ok(())
    }

    /// Reads every `Worker_*.log` in a runner's `_diag` folder (links are not followed): each
    /// action a `Check if action archive` line names has the `.used` of its archive refreshed when
    /// it is cached, and is queued for the background builder when it is not. Answers how many
    /// distinct actions the logs named, at most [`MAX_WORKER_LOG_ACTIONS`]: the logs are written by
    /// the job, so the read is bounded (see `read_worker_logs`).
    pub async fn record_worker_logs(&self, diag: &Path) -> Result<usize> {
        let folder = diag.to_path_buf();
        let actions = tokio::task::spawn_blocking(move || read_worker_logs(&folder)).await??;
        for action in &actions {
            let archive = Archive::at(self.archive_path(action));
            let _held = self.lock().await;
            if archive.path.is_file() && archive.record.is_file() {
                if let Err(error) = touch(&archive.used) {
                    tracing::warn!(
                        "Runner cache: could not record the use of {}: {error}",
                        archive.path.display()
                    );
                }
            } else {
                self.enqueue(action.clone());
            }
        }
        Ok(actions.len())
    }

    /// Queues `action` for the background builder, which runs one build at a time, started on
    /// the current Tokio runtime when there is none running. The queue is bounded.
    fn enqueue(&self, action: ActionRef) {
        let start = {
            let mut queue = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
            if queue.known.contains(&action) {
                return;
            }
            if queue.pending.len() >= MAX_QUEUED {
                tracing::debug!(
                    "Runner cache: {} archives already wait to be built; {} waits for a later runner",
                    queue.pending.len(),
                    action.name()
                );
                return;
            }
            queue.known.insert(action.clone());
            queue.pending.push_back(action);
            !std::mem::replace(&mut queue.working, true)
        };
        if start {
            if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                runtime.spawn(self.clone().build_queued());
            } else {
                let mut queue = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
                queue.working = false;
            }
        }
    }

    /// The background builder: builds queued archives one at a time until the queue is empty.
    async fn build_queued(self) {
        loop {
            let next = {
                let mut queue = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
                let Some(next) = queue.pending.pop_front() else {
                    queue.working = false;
                    return;
                };
                next
            };
            if let Err(error) = self.build_archive(&next).await {
                tracing::info!(
                    "Runner cache: no archive of {} (a private action is skipped): {error:#}",
                    next.name()
                );
            }
            self.queue
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .known
                .remove(&next);
        }
    }

    /// Every archive on disk, read from `actions/<owner>_<repo>/`.
    fn archives(&self) -> Vec<Archive> {
        let mut found = Vec::new();
        for folder in children(&self.actions()) {
            if !is_real_dir(&folder) {
                continue;
            }
            for file in children(&folder) {
                let is_archive = file
                    .file_name()
                    .and_then(OsStr::to_str)
                    .is_some_and(|name| name.ends_with(".tar.gz"))
                    && fs::symlink_metadata(&file).is_ok_and(|metadata| metadata.is_file());
                if is_archive {
                    found.push(Archive::at(file));
                }
            }
        }
        found
    }

    /// Start's check of every archive before a runner is created, one at a time under the lock:
    /// an archive whose SHA-256 does not match its `.sha256`, that cannot be read, or that has no
    /// `.sha256`, is deleted, so the runner downloads that action from GitHub itself. Its next
    /// worker log names it again, which queues it to be built afresh.
    pub(crate) async fn verify_archives(&self) {
        for archive in self.archives() {
            let _held = self.lock().await;
            if let Some(reason) = check_archive(&archive).await {
                evict_archive(&archive, reason);
            }
        }
    }
}

/// The tool store.
impl RunnerCache {
    /// Every entry of the store that has its folder, with the path its manifest has or would have.
    fn store_entries(&self) -> Vec<StoreEntry> {
        let mut found = Vec::new();
        for tool in children(&self.store()) {
            for version in children(&tool).into_iter().filter(|path| is_real_dir(path)) {
                for arch in children(&version)
                    .into_iter()
                    .filter(|path| is_real_dir(path))
                {
                    let (Some(tool_name), Some(version_name), Some(arch_name)) =
                        (file_name(&tool), file_name(&version), file_name(&arch))
                    else {
                        continue;
                    };
                    found.push(StoreEntry {
                        name: format!("{tool_name}/{version_name}/{arch_name}"),
                        tool: tool_name,
                        version: version_name,
                        manifest: with_suffix(&arch, ".sha256"),
                        arch: arch_name,
                        dir: arch,
                    });
                }
            }
        }
        found
    }

    /// Prepare's fill of a GitHub runner's own tool folder, `tools/runners/<environment>` (mode
    /// 0777, as are its `<tool>/` and `<tool>/<version>/`, since a non-root job may add to them):
    /// each store entry is copied into it while every file is hashed, under the lock, and kept
    /// only when the copy matches the entry's manifest. Then its `<arch>.complete` marker, which
    /// `@actions/tool-cache` checks, is written. An entry that does not match is evicted from the
    /// store and not copied. Failures are logged, and the runner starts with what was copied.
    pub(crate) async fn fill_runner_tools(&self, environment: PreparedEnvironmentId) {
        let folder = self.runner_tools(environment);
        if let Err(error) = shared_folder(&self.runner_tools_root(), &folder) {
            tracing::warn!(
                "Runner cache: could not create the runner tool folder {}: {error}; the runner starts without cached tools",
                folder.display()
            );
            return;
        }
        for entry in self.store_entries() {
            let version = folder.join(&entry.tool).join(&entry.version);
            if version.join(format!("{}.complete", entry.arch)).exists() {
                continue;
            }
            let _held = self.lock().await;
            if !is_real_dir(&entry.dir) || !entry.manifest.is_file() {
                continue;
            }
            let staging = match self.new_staging("copy") {
                Ok(staging) => staging,
                Err(error) => {
                    tracing::warn!("Runner cache: could not stage a tool copy: {error}");
                    return;
                }
            };
            let copy = staging.join("entry");
            let (source, manifest, target) =
                (entry.dir.clone(), entry.manifest.clone(), copy.clone());
            let checked =
                tokio::task::spawn_blocking(move || copy_checked(&source, &manifest, &target))
                    .await
                    .unwrap_or_else(|error| Err(CopyError::Target(io::Error::other(error))));
            match checked {
                Ok(()) => {
                    if let Err(error) = place_runner_tool(&folder, &version, &entry.arch, &copy) {
                        tracing::warn!(
                            "Runner cache: could not give the runner {} the tool {}: {error}",
                            folder.display(),
                            entry.name
                        );
                    }
                }
                Err(CopyError::Source(reason)) => {
                    evict_tool(&entry, reason);
                }
                Err(CopyError::Target(error)) => tracing::warn!(
                    "Runner cache: could not copy the tool {} for the runner {}: {error}",
                    entry.name,
                    folder.display()
                ),
            }
            let _ = remove_tree(&staging).await;
        }
    }

    /// Harvest from a cleaned-up runner's tool cache (the folder holding `<tool>/<version>/<arch>`):
    /// each entry with its `<arch>.complete` marker that the store does not have is copied, never
    /// following a link, while every file is hashed, into an agent-owned staging folder; its
    /// manifest is written; and both are renamed into the store. An entry holding an absolute
    /// link, a link that resolves outside it, or anything that is not a file, folder or link is
    /// refused whole. Answers how many entries were stored. Run after `docker rm`, so no process
    /// of the job can still write.
    pub async fn harvest(&self, tool_cache: &Path) -> Result<usize> {
        let mut stored = 0;
        if !is_real_dir(tool_cache) {
            return Ok(stored);
        }
        for (tool, version, arch, entry) in complete_entries(tool_cache) {
            let name = format!("{tool}/{version}/{arch}");
            let target = self.store().join(&tool).join(&version).join(&arch);
            let manifest = with_suffix(&target, ".sha256");
            if fs::symlink_metadata(&target).is_ok() || fs::symlink_metadata(&manifest).is_ok() {
                continue;
            }
            let staging = self.new_staging("harvest").with_context(|| {
                format!("creating a staging folder in {}", self.staging().display())
            })?;
            let (source, staged) = (entry.clone(), staging.clone());
            let copied = tokio::task::spawn_blocking(move || stage_harvest(&source, &staged))
                .await
                .unwrap_or_else(|error| Err(CopyError::Target(io::Error::other(error))));
            match copied {
                Ok(()) => {
                    let _held = self.lock().await;
                    match place_harvest(&staging, &target, &manifest) {
                        Ok(true) => {
                            stored += 1;
                            tracing::info!(
                                "Runner cache: harvested the tool {name} into the store"
                            );
                        }
                        Ok(false) => {}
                        Err(error) => {
                            tracing::warn!(
                                "Runner cache: could not store the tool {name}: {error}"
                            );
                            let _ = remove_tree_blocking(&target);
                            let _ = fs::remove_file(&manifest);
                        }
                    }
                }
                Err(CopyError::Source(_)) => tracing::warn!(
                    "Runner cache: refused to harvest the tool {name} from {}: it holds an absolute link, a link out of it, a file that is not a regular file, or a file the agent cannot read",
                    entry.display()
                ),
                Err(CopyError::Target(error)) => {
                    tracing::warn!("Runner cache: could not harvest the tool {name}: {error}");
                }
            }
            let _ = remove_tree(&staging).await;
        }
        Ok(stored)
    }
}

/// Start and the runner's own folders.
impl RunnerCache {
    /// Start's part, with the lock held by the caller until `docker create`: creates `actions/`
    /// (mounted read-only, so it must exist) and the runner's own tool folder when Prepare made
    /// none, answering the arguments for what is there. A runner sharing the socket (`work` is its
    /// work folder) instead gets the prepared folder renamed to `<work>/_tool`. Never fails: a
    /// part that cannot be set up is logged and left out.
    pub(crate) fn start_args(
        &self,
        environment: PreparedEnvironmentId,
        work: Option<&Path>,
    ) -> Vec<String> {
        let args = mounts(work.is_some())
            .iter()
            .filter(|&&mount| self.set_up(mount, environment))
            .flat_map(|&mount| self.mount_args(mount, environment))
            .collect();
        if let Some(work) = work {
            move_into_work_folder(&self.runner_tools(environment), &work.join("_tool"));
        }
        args
    }

    /// Creates the source of `mount` for Start, answering whether it is there.
    fn set_up(&self, mount: Mount, environment: PreparedEnvironmentId) -> bool {
        match mount {
            Mount::Archives => match fs::create_dir_all(self.actions()) {
                Ok(()) => true,
                Err(error) => {
                    tracing::warn!(
                        "Runner cache: could not create {}: {error}; the runner starts without cached actions",
                        self.actions().display()
                    );
                    false
                }
            },
            Mount::Tools => {
                let folder = self.runner_tools(environment);
                match shared_folder(&self.runner_tools_root(), &folder) {
                    Ok(()) => true,
                    Err(error) => {
                        tracing::warn!(
                            "Runner cache: could not create the runner tool folder {}: {error}; the runner starts without cached tools",
                            folder.display()
                        );
                        false
                    }
                }
            }
        }
    }

    /// The runner's own tool folder, when it exists: to remove after a failed Start.
    pub(crate) fn runner_tools_present(
        &self,
        environment: PreparedEnvironmentId,
    ) -> Option<PathBuf> {
        let folder = self.runner_tools(environment);
        is_real_dir(&folder).then_some(folder)
    }
}

/// The hourly pass. The Docker side, the container listing, is [`crate::docker::check_runner_cache`].
impl RunnerCache {
    /// Re-hashes every archive and tool-store entry, evicting those that do not match
    /// (`hash-mismatch`) or have nothing recorded (`no-manifest`), archives not looked up for 14
    /// days (`unused`; with no `.used`, 14 days after they were built: `expired`), and tools
    /// harvested over 30 days ago (`expired`). Also removes orphan `.sha256` and `.used` files,
    /// orphan manifests, empty folders and stale staging. Each entry is checked under the lock.
    pub(crate) async fn verify_and_expire(&self, summary: &mut PassSummary) {
        let now = SystemTime::now();
        for archive in self.archives() {
            let _held = self.lock().await;
            let reason = match check_archive(&archive).await {
                Some(reason) => Some(reason),
                None => match archive.last_use() {
                    Some((used, true)) if older_than(now, used, UNUSED_AFTER) => {
                        Some(Reason::Unused)
                    }
                    Some((built, false)) if older_than(now, built, UNUSED_AFTER) => {
                        Some(Reason::Expired)
                    }
                    _ => None,
                },
            };
            if let Some(reason) = reason {
                summary.add(evict_archive(&archive, reason));
            }
        }
        for entry in self.store_entries() {
            let _held = self.lock().await;
            let reason = if !entry.manifest.is_file() {
                Some(Reason::NoManifest)
            } else if modified(&entry.manifest)
                .is_ok_and(|harvested| older_than(now, harvested, TOOL_EXPIRES_AFTER))
            {
                Some(Reason::Expired)
            } else {
                let (dir, manifest) = (entry.dir.clone(), entry.manifest.clone());
                match tokio::task::spawn_blocking(move || verify_entry(&dir, &manifest)).await {
                    Ok(Ok(())) => None,
                    Ok(Err(CopyError::Source(reason))) => Some(reason),
                    Ok(Err(CopyError::Target(error))) => {
                        tracing::warn!(
                            "Runner cache: could not check the tool {}: {error}",
                            entry.name
                        );
                        None
                    }
                    Err(error) => {
                        tracing::warn!(
                            "Runner cache: could not check the tool {}: {error}",
                            entry.name
                        );
                        None
                    }
                }
            };
            if let Some(reason) = reason {
                summary.add(evict_tool(&entry, reason));
            }
        }
        let _held = self.lock().await;
        self.sweep_orphans(now).await;
    }

    /// Companions with no archive, manifests with no entry, empty folders and stale staging.
    async fn sweep_orphans(&self, now: SystemTime) {
        for folder in children(&self.actions())
            .into_iter()
            .filter(|path| is_real_dir(path))
        {
            for file in children(&folder) {
                let Some(name) = file_name(&file) else {
                    continue;
                };
                let archive = name
                    .strip_suffix(".sha256")
                    .or_else(|| name.strip_suffix(".used"))
                    .filter(|archive| archive.ends_with(".tar.gz"));
                if let Some(archive) = archive {
                    if fs::symlink_metadata(folder.join(archive)).is_err() {
                        let _ = fs::remove_file(&file);
                    }
                }
            }
            let _ = fs::remove_dir(&folder);
        }
        for tool in children(&self.store())
            .into_iter()
            .filter(|path| is_real_dir(path))
        {
            for version in children(&tool).into_iter().filter(|path| is_real_dir(path)) {
                for file in children(&version) {
                    let orphan = file_name(&file)
                        .and_then(|name| name.strip_suffix(".sha256").map(str::to_owned))
                        .is_some_and(|arch| fs::symlink_metadata(version.join(arch)).is_err());
                    if orphan {
                        let _ = fs::remove_file(&file);
                    }
                }
                let _ = fs::remove_dir(&version);
            }
            let _ = fs::remove_dir(&tool);
        }
        for staging in children(&self.staging()) {
            if modified(&staging).is_ok_and(|made| older_than(now, made, STAGING_STALE_AFTER)) {
                let _ = remove_tree(&staging).await;
            }
        }
    }

    /// Under the lock, with `owned` the environments that have a container of the agent (in any
    /// state): renames each runner tool folder older than an hour whose environment is not among
    /// them to `removing/`, answering how many. The caller then removes everything in `removing/`
    /// outside the lock ([`Self::removal_leftovers`]).
    pub(crate) fn move_stale_runner_tools_aside(
        &self,
        owned: &HashSet<String>,
    ) -> io::Result<usize> {
        let now = SystemTime::now();
        let mut moved = 0;
        for folder in children(&self.runner_tools_root()) {
            let Some(name) = file_name(&folder) else {
                continue;
            };
            let stale = is_real_dir(&folder)
                && !owned.contains(&name)
                && modified(&folder).is_ok_and(|made| older_than(now, made, ORPHAN_AFTER));
            if stale {
                fs::create_dir_all(self.removing())?;
                fs::rename(
                    &folder,
                    self.removing()
                        .join(format!("{name}-{}", uuid::Uuid::new_v4().simple())),
                )?;
                tracing::info!(
                    "Runner cache: removing the tool folder {}: no container of its runner, and older than an hour",
                    folder.display()
                );
                moved += 1;
            }
        }
        Ok(moved)
    }

    /// Everything in `removing/`: runner folders moved aside, this pass or an earlier one whose
    /// removal did not finish.
    pub(crate) fn removal_leftovers(&self) -> Vec<PathBuf> {
        children(&self.removing())
    }

    /// Over the limit, evicts action archives least recently used first, then tool entries oldest
    /// harvest first, until under 90% of it (`over-cap`). Only `actions/` and `tools/store/` are
    /// measured and evicted from: runners' own folders and staging never count, and nothing
    /// outside `runner-cache/` is ever touched.
    pub(crate) async fn enforce_cap(&self, summary: &mut PassSummary) {
        let (actions, store) = (self.actions(), self.store());
        let mut used = tokio::task::spawn_blocking(move || {
            tree_bytes(&actions).saturating_add(tree_bytes(&store))
        })
        .await
        .unwrap_or(0);
        if used > self.max_bytes {
            let target = self.max_bytes - self.max_bytes / 10;
            tracing::info!(
                "Runner cache {}: {used} bytes, over its limit of {} bytes; evicting down to {target} bytes",
                self.root.display(),
                self.max_bytes
            );
            let mut archives: Vec<(SystemTime, Archive)> = self
                .archives()
                .into_iter()
                .map(|archive| {
                    (
                        archive
                            .last_use()
                            .map_or(SystemTime::UNIX_EPOCH, |(at, _)| at),
                        archive,
                    )
                })
                .collect();
            archives.sort_by_key(|(at, _)| *at);
            for (_, archive) in archives {
                if used <= target {
                    break;
                }
                let _held = self.lock().await;
                if archive.path.is_file() {
                    let freed = evict_archive(&archive, Reason::OverCap);
                    used = used.saturating_sub(freed);
                    summary.add(freed);
                }
            }
            let mut tools: Vec<(SystemTime, StoreEntry)> = self
                .store_entries()
                .into_iter()
                .map(|entry| {
                    (
                        modified(&entry.manifest).unwrap_or(SystemTime::UNIX_EPOCH),
                        entry,
                    )
                })
                .collect();
            tools.sort_by_key(|(at, _)| *at);
            for (_, entry) in tools {
                if used <= target {
                    break;
                }
                let _held = self.lock().await;
                if is_real_dir(&entry.dir) {
                    let freed = evict_tool(&entry, Reason::OverCap);
                    used = used.saturating_sub(freed);
                    summary.add(freed);
                }
            }
        }
        summary.used_bytes = used;
    }
}

/// A socket runner's tool cache is `<work folder>/_tool`: the prepared folder is renamed there
/// (one rename on one file system). If that fails (`EXDEV` or any other error), the runner
/// gets an empty `_tool` and the prepared folder is removed.
fn move_into_work_folder(folder: &Path, tools: &Path) {
    if !is_real_dir(folder) {
        return;
    }
    if let Err(error) = fs::rename(folder, tools) {
        tracing::warn!(
            "Runner cache: could not move {} to {}: {error}; the runner starts with an empty tool cache",
            folder.display(),
            tools.display()
        );
        let _ = remove_tree_blocking(folder);
        let _ = fs::create_dir_all(tools);
    }
}

/// Deletes an archive and its companions, logging why, and answers the bytes freed.
fn evict_archive(archive: &Archive, reason: Reason) -> u64 {
    let bytes = archive.bytes();
    archive.remove();
    tracing::info!(
        "Runner cache: evicted the action archive {} ({}), {bytes} bytes freed",
        archive.path.display(),
        reason.as_str()
    );
    bytes
}

/// Deletes a tool-store entry and its manifest, logging why, and answers the bytes freed.
fn evict_tool(entry: &StoreEntry, reason: Reason) -> u64 {
    let bytes = entry.bytes();
    entry.remove();
    tracing::info!(
        "Runner cache: evicted the tool {} ({}), {bytes} bytes freed",
        entry.name,
        reason.as_str()
    );
    bytes
}

/// Why `archive` must go, if it must: no record, or content that does not match it.
async fn check_archive(archive: &Archive) -> Option<Reason> {
    let Ok(record) = fs::read_to_string(&archive.record) else {
        return Some(Reason::NoManifest);
    };
    let recorded = record
        .split_whitespace()
        .next()
        .map(str::to_ascii_lowercase);
    let path = archive.path.clone();
    let actual = tokio::task::spawn_blocking(move || hash_file(&path))
        .await
        .unwrap_or_else(|error| Err(io::Error::other(error)));
    match (recorded, actual) {
        (Some(recorded), Ok(actual)) if recorded == actual => None,
        _ => Some(Reason::HashMismatch),
    }
}

/// Why a tool copy failed: a source that must not be used (refused, unreadable, or not what its
/// manifest says), or a target that could not be written.
#[derive(Debug)]
enum CopyError {
    Source(Reason),
    Target(io::Error),
}

/// One node of a tool entry, as its manifest lists it.
enum Node {
    Folder,
    File { mode: u32, sha256: String },
    Link { sha256: String },
}

impl Node {
    fn line(&self, path: &str) -> String {
        match self {
            Self::Folder => format!("d {path}"),
            Self::File { mode, sha256 } => format!("f {mode:04o} {sha256} {path}"),
            Self::Link { sha256 } => format!("l {sha256} {path}"),
        }
    }
}

/// Walks `source` without following a link and, with `target`, copies it there while hashing
/// every file: links are recreated with the same target, files get the source's permission bits.
/// Answers the manifest's lines, sorted by path. An absolute link, anything that is not a file,
/// folder or link, a name that is not UTF-8 or holds a line break, or a file swapped between
/// being listed and opened is [`CopyError::Source`]; so is any read error.
fn copy_tree(source: &Path, target: Option<&Path>) -> Result<String, CopyError> {
    let refused = |_| CopyError::Source(Reason::HashMismatch);
    if let Some(target) = target {
        fs::create_dir(target).map_err(CopyError::Target)?;
    }
    let mut lines = BTreeMap::new();
    let mut pending = vec![String::new()];
    while let Some(relative) = pending.pop() {
        let folder = source.join(&relative);
        let mut entries: Vec<_> = fs::read_dir(&folder)
            .map_err(refused)?
            .collect::<io::Result<_>>()
            .map_err(refused)?;
        entries.sort_by_key(fs::DirEntry::file_name);
        for entry in entries {
            let name = entry.file_name();
            let Some(name) = name.to_str().filter(|name| !name.contains(['\n', '\r'])) else {
                return Err(CopyError::Source(Reason::HashMismatch));
            };
            let path = if relative.is_empty() {
                name.to_owned()
            } else {
                format!("{relative}/{name}")
            };
            let from = source.join(&path);
            let to = target.map(|target| target.join(&path));
            let metadata = fs::symlink_metadata(&from).map_err(refused)?;
            let kind = metadata.file_type();
            let node = if kind.is_symlink() {
                let link = fs::read_link(&from).map_err(refused)?;
                if link.is_absolute() {
                    return Err(CopyError::Source(Reason::HashMismatch));
                }
                if let Some(to) = &to {
                    platform::symlink(&link, to).map_err(CopyError::Target)?;
                }
                Node::Link {
                    sha256: hex(&Sha256::digest(link.as_os_str().as_encoded_bytes())),
                }
            } else if kind.is_dir() {
                if let Some(to) = &to {
                    fs::create_dir(to).map_err(CopyError::Target)?;
                }
                pending.push(path.clone());
                Node::Folder
            } else if kind.is_file() {
                let mode = platform::mode(&metadata);
                let sha256 = copy_file(&from, &metadata, to.as_deref(), mode)?;
                Node::File { mode, sha256 }
            } else {
                return Err(CopyError::Source(Reason::HashMismatch));
            };
            lines.insert(path.clone(), node.line(&path));
        }
    }
    Ok(lines.into_values().fold(String::new(), |mut text, line| {
        text.push_str(&line);
        text.push('\n');
        text
    }))
}

/// Hashes `from` (and copies it to `to`, with `mode`), refusing a file that is not the one
/// `listed` describes: one swapped for another, a link or a special file after it was listed.
fn copy_file(
    from: &Path,
    listed: &fs::Metadata,
    to: Option<&Path>,
    mode: u32,
) -> Result<String, CopyError> {
    let refused = |_| CopyError::Source(Reason::HashMismatch);
    let mut file = fs::File::open(from).map_err(refused)?;
    let opened = file.metadata().map_err(refused)?;
    if !opened.is_file() || !platform::same_file(listed, &opened) {
        return Err(CopyError::Source(Reason::HashMismatch));
    }
    let mut out = match to {
        Some(to) => Some(
            fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(to)
                .map_err(CopyError::Target)?,
        ),
        None => None,
    };
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer).map_err(refused)?;
        if read == 0 {
            break;
        }
        let chunk = buffer.get(..read).unwrap_or_default();
        hasher.update(chunk);
        if let Some(out) = out.as_mut() {
            out.write_all(chunk).map_err(CopyError::Target)?;
        }
    }
    if let (Some(out), Some(to)) = (out, to) {
        out.sync_all().map_err(CopyError::Target)?;
        drop(out);
        platform::set_mode(to, mode).map_err(CopyError::Target)?;
    }
    Ok(hex(&hasher.finalize()))
}

/// The manifest of an entry whose lines are `listing`: their SHA-256, then the lines.
fn manifest_text(listing: &str) -> String {
    format!("{}\n{listing}", hex(&Sha256::digest(listing.as_bytes())))
}

/// Whether `manifest` (read from disk) is intact and lists exactly `listing`.
fn manifest_matches(manifest: &str, listing: &str) -> bool {
    manifest.split_once('\n').is_some_and(|(hash, recorded)| {
        recorded == listing && hash == hex(&Sha256::digest(recorded.as_bytes()))
    })
}

/// Copies the store entry `source` to `target` while hashing it, and checks the copy against
/// `manifest`. A mismatch is [`CopyError::Source`].
fn copy_checked(source: &Path, manifest: &Path, target: &Path) -> Result<(), CopyError> {
    let recorded =
        fs::read_to_string(manifest).map_err(|_| CopyError::Source(Reason::HashMismatch))?;
    let listing = copy_tree(source, Some(target))?;
    if manifest_matches(&recorded, &listing) {
        Ok(())
    } else {
        Err(CopyError::Source(Reason::HashMismatch))
    }
}

/// The pass's check of a store entry: hashes it, without copying, against its manifest.
fn verify_entry(dir: &Path, manifest: &Path) -> Result<(), CopyError> {
    let recorded =
        fs::read_to_string(manifest).map_err(|_| CopyError::Source(Reason::HashMismatch))?;
    let listing = copy_tree(dir, None)?;
    if manifest_matches(&recorded, &listing) {
        Ok(())
    } else {
        Err(CopyError::Source(Reason::HashMismatch))
    }
}

/// Harvest's copy of a runner's entry `source` into `<staging>/entry`, with its manifest in
/// `<staging>/manifest`. The staged copy is the agent's own, so its links are checked there: one
/// that does not resolve inside it refuses the entry.
fn stage_harvest(source: &Path, staging: &Path) -> Result<(), CopyError> {
    let entry = staging.join("entry");
    let listing = copy_tree(source, Some(&entry))?;
    match link_out_of(&entry) {
        Ok(None) => {}
        Ok(Some(_)) => return Err(CopyError::Source(Reason::HashMismatch)),
        Err(error) => return Err(CopyError::Target(error)),
    }
    fs::write(staging.join("manifest"), manifest_text(&listing)).map_err(CopyError::Target)
}

/// Renames a staged harvest into the store, the entry before its manifest (so an entry is never
/// listed by a manifest before it is whole). Answers false when the store got the entry meanwhile.
fn place_harvest(staging: &Path, target: &Path, manifest: &Path) -> io::Result<bool> {
    if fs::symlink_metadata(target).is_ok() || fs::symlink_metadata(manifest).is_ok() {
        return Ok(false);
    }
    if let Some(version) = target.parent() {
        fs::create_dir_all(version)?;
    }
    fs::rename(staging.join("entry"), target)?;
    fs::rename(staging.join("manifest"), manifest)?;
    Ok(true)
}

/// Puts a verified copy in a runner's tool folder as `<version>/<arch>`, with `<arch>.complete`.
/// The `<tool>/` and `<tool>/<version>/` levels are mode 0777.
fn place_runner_tool(folder: &Path, version: &Path, arch: &str, copy: &Path) -> io::Result<()> {
    if let Some(tool) = version.parent() {
        shared_folder(folder, tool)?;
    }
    shared_folder(folder, version)?;
    let target = version.join(arch);
    remove_tree_blocking(&target)?;
    fs::rename(copy, &target)?;
    fs::write(version.join(format!("{arch}.complete")), "")
}

/// Every `<tool>/<version>/<arch>` folder under `tool_cache` that has its `<arch>.complete` file,
/// with plain names; links are never followed.
fn complete_entries(tool_cache: &Path) -> Vec<(String, String, String, PathBuf)> {
    let mut found = Vec::new();
    for tool in children(tool_cache)
        .into_iter()
        .filter(|path| is_real_dir(path))
    {
        for version in children(&tool).into_iter().filter(|path| is_real_dir(path)) {
            for marker in children(&version) {
                let arch = file_name(&marker)
                    .and_then(|name| name.strip_suffix(".complete").map(str::to_owned))
                    .filter(|arch| plain_name(arch));
                let Some(arch) = arch else {
                    continue;
                };
                let entry = version.join(&arch);
                let marked = fs::symlink_metadata(&marker).is_ok_and(|metadata| metadata.is_file());
                if let (true, true, Some(tool_name), Some(version_name)) = (
                    marked,
                    is_real_dir(&entry),
                    file_name(&tool).filter(|name| plain_name(name)),
                    file_name(&version).filter(|name| plain_name(name)),
                ) {
                    found.push((tool_name, version_name, arch, entry));
                }
            }
        }
    }
    found
}

/// A tool, version or arch name the store takes: letters, digits, `.`, `_`, `+` and `-`, not
/// starting with `.`.
fn plain_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '+' | '-'))
}

/// Every action named by the `Worker_*.log` files in `diag` (regular files only), each once, in
/// the order first named. The logs are job-controlled, so the read is bounded: at most
/// [`MAX_WORKER_LOGS`] files and [`MAX_LOG_BYTES`] in all, and it stops at
/// [`MAX_WORKER_LOG_ACTIONS`] distinct actions.
fn read_worker_logs(diag: &Path) -> io::Result<Vec<ActionRef>> {
    let mut actions = Vec::new();
    if !is_real_dir(diag) {
        return Ok(actions);
    }
    let mut seen = HashSet::new();
    let mut budget = MAX_LOG_BYTES;
    let Ok(entries) = fs::read_dir(diag) else {
        return Ok(actions);
    };
    let logs = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|file| {
            file_name(file).is_some_and(|name| name.starts_with("Worker_"))
                && file.extension().is_some_and(|extension| extension == "log")
                && fs::symlink_metadata(file).is_ok_and(|metadata| metadata.is_file())
        })
        .take(MAX_WORKER_LOGS);
    for file in logs {
        if budget == 0 || actions.len() >= MAX_WORKER_LOG_ACTIONS {
            break;
        }
        let mut bytes = Vec::new();
        fs::File::open(&file)?
            .take(budget)
            .read_to_end(&mut bytes)?;
        budget = budget.saturating_sub(u64::try_from(bytes.len()).unwrap_or(u64::MAX));
        for action in String::from_utf8_lossy(&bytes)
            .lines()
            .filter_map(parse_lookup)
        {
            if seen.insert(action.clone()) {
                actions.push(action);
                if actions.len() >= MAX_WORKER_LOG_ACTIONS {
                    break;
                }
            }
        }
    }
    Ok(actions)
}

/// Creates `folder` (and `root`, mode 0755, if missing) with mode 0777 whatever the umask, since
/// it belongs to one runner whose job may run as a non-root user.
fn shared_folder(root: &Path, folder: &Path) -> io::Result<()> {
    fs::create_dir_all(root)?;
    match fs::create_dir(folder) {
        Err(error) if error.kind() != io::ErrorKind::AlreadyExists => return Err(error),
        _ => {}
    }
    if !is_real_dir(folder) {
        return Err(io::Error::other(format!(
            "{} is not a folder",
            folder.display()
        )));
    }
    platform::set_mode(folder, 0o777)
}

/// Creates `path` if it is missing and sets its mtime to now.
fn touch(path: &Path) -> io::Result<()> {
    fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?
        .set_modified(SystemTime::now())
}

/// `git args` with #297's hardened helper: no user or system configuration, no prompt, no
/// credentials, bounded by `timeout`.
async fn git(args: &[&OsStr], timeout: Duration) -> Result<String> {
    crate::git_cache::git(args, &[], None, timeout).await
}

fn hash_file(path: &Path) -> io::Result<String> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    io::copy(&mut file, &mut hasher)?;
    Ok(hex(&hasher.finalize()))
}

fn hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .fold(String::with_capacity(64), |mut out, byte| {
            let _ = write!(out, "{byte:02x}");
            out
        })
}

/// The bytes of the files under `root`, links not followed; an unreadable folder counts as empty.
fn tree_bytes(root: &Path) -> u64 {
    let mut total = 0_u64;
    let mut pending = vec![root.to_path_buf()];
    while let Some(folder) = pending.pop() {
        let Ok(entries) = fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            if metadata.is_dir() {
                pending.push(entry.path());
            } else if metadata.is_file() {
                total = total.saturating_add(metadata.len());
            }
        }
    }
    total
}

/// The entries of `folder`, none when it cannot be read.
fn children(folder: &Path) -> Vec<PathBuf> {
    fs::read_dir(folder)
        .map(|entries| entries.flatten().map(|entry| entry.path()).collect())
        .unwrap_or_default()
}

fn file_name(path: &Path) -> Option<String> {
    path.file_name().and_then(OsStr::to_str).map(str::to_owned)
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

fn modified(path: &Path) -> io::Result<SystemTime> {
    fs::symlink_metadata(path)?.modified()
}

fn older_than(now: SystemTime, then: SystemTime, age: Duration) -> bool {
    now.duration_since(then).is_ok_and(|elapsed| elapsed > age)
}

/// File modes, links and identity, which the cache needs and which only Unix has.
#[cfg(unix)]
mod platform {
    use std::{
        fs, io,
        os::unix::fs::{MetadataExt as _, PermissionsExt as _},
        path::Path,
    };

    pub(super) fn mode(metadata: &fs::Metadata) -> u32 {
        metadata.permissions().mode() & 0o777
    }

    pub(super) fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
    }

    pub(super) fn symlink(target: &Path, link: &Path) -> io::Result<()> {
        std::os::unix::fs::symlink(target, link)
    }

    pub(super) fn same_file(a: &fs::Metadata, b: &fs::Metadata) -> bool {
        a.dev() == b.dev() && a.ino() == b.ino()
    }
}

#[cfg(not(unix))]
mod platform {
    use std::{fs, io, path::Path};

    pub(super) fn mode(_metadata: &fs::Metadata) -> u32 {
        0o644
    }

    pub(super) fn set_mode(_path: &Path, _mode: u32) -> io::Result<()> {
        Ok(())
    }

    pub(super) fn symlink(_target: &Path, _link: &Path) -> io::Result<()> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }

    pub(super) fn same_file(_a: &fs::Metadata, _b: &fs::Metadata) -> bool {
        true
    }
}
