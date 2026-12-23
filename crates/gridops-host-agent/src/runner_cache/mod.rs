//! The verified runner cache (#299), under `<state dir>/runner-cache`: the action archives a GitHub
//! runner reads instead of downloading each action (`ACTIONS_RUNNER_ACTION_ARCHIVE_CACHE`), a store
//! of tool versions each runner gets bind-mounted read-only into its tool cache
//! (`RUNNER_TOOL_CACHE`; #365: nothing is copied), and the hourly verify-and-prune pass over both.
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
//! - `tools/store/<tool>/<version>/<arch>.unit/`, one unit: `<arch>/`, the tool's files as a job's
//!   `@actions/tool-cache` left them, and `<arch>.complete`, the empty marker the toolkit checks.
//!   Beside it the manifest `<arch>.unit.sha256`: one line per folder, file (its mode and SHA-256)
//!   and link (the SHA-256 of its target) of `<arch>/`, sorted by path, after a first line holding
//!   the SHA-256 of those lines; the marker is not hashed, but a unit without it fails the check.
//!   Its mtime is when the unit was harvested. `<arch>` is named as Node's `os.arch()` names it
//!   (`x64`, `arm64`). The unit is the one folder Start mounts, the pass verifies, expires, counts
//!   and evicts, and harvest skips, so nothing inside a mounted unit is ever renamed or deleted.
//!   The layout before #365, `<arch>/` beside `<arch>.sha256`, is converted in place by renames
//!   ([`RunnerCache::convert_old_store`]).
//! - A runner's tool cache: Start mounts each unit of the host's arch that has its manifest
//!   read-only at `<root>/<tool>/<version>`, so the toolkit finds `<version>/<arch>` and
//!   `<version>/<arch>.complete` there. `<root>` is `<work folder>/_tool` for a runner that shares
//!   the Docker socket, and otherwise the runner's own folder `tools/runners/<environment>/`,
//!   mounted read-write at `/gridops-runner-cache/tools`. The agent makes `<root>`, each `<tool>/`
//!   and each `<tool>/<version>/` mount point itself, mode 0777, before `docker create`. On the
//!   host, where the mounts do not exist and where a container job started through the socket
//!   looks, they are empty, writable folders with no marker: a clean cache miss. A job may add a
//!   version there; Cleanup harvests it into the store. In a work folder in memory (#414), which
//!   the agent cannot reach, [`crate::docker`] makes them, and copies out what Cleanup reads.
//! - `evicted/<tool>/<version>/<arch>.unit-<id>/`: a unit the pass evicted while a runner may still
//!   mount it. Eviction renames it here (a bind mount keeps referring to the renamed folder); a
//!   later pass deletes it once no container of the agent, in any state, mounts its store path. It
//!   never counts against the cap.
//! - `staging/` and `removing/`: the agent's own work in progress, never counted or mounted.
//!
//! This module needs no Docker. The Docker side (the mounts at Start, reading the worker log and
//! harvesting at Cleanup, listing the containers for the hourly pass) is in [`crate::docker`].

use std::{
    collections::{HashSet, VecDeque},
    ffi::OsStr,
    fs,
    io::{self, Read as _},
    path::{Path, PathBuf},
    sync::{Arc, Mutex as StdMutex, PoisonError},
    time::{Duration, SystemTime},
};

use anyhow::{Context as _, Result};
use gridops_core::fleet::ids::PreparedEnvironmentId;
use sha2::{Digest as _, Sha256};
use tokio::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};

use crate::tree::{
    children, file_name, hex, is_direct_child, is_real_dir, modified, older_than, remove_tree,
    remove_tree_blocking, shared_folder, still_is, touch, tree_bytes, with_suffix,
};
pub mod go;

use crate::verified_tree::{
    self, CopyError, Eviction, PassSummary, Reason, place_harvest, stage_harvest, verify_entry,
};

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
/// What a tool-store unit's folder name adds to its `<arch>`.
const UNIT: &str = ".unit";
/// What `@actions/tool-cache`'s marker of a finished `<arch>` adds to its name.
const MARKER: &str = ".complete";
/// The label of every overlay volume the agent makes: the runner's environment, as on its
/// containers (#377).
pub const OVERLAY_LABEL: &str = "io.gridops.fleet.environment";
/// The only upstream of action archives in production.
const GITHUB: &str = "https://github.com";
/// An archive not used for this long is evicted.
const UNUSED_AFTER: Duration = Duration::from_hours(14 * 24);
/// A tool-store entry is evicted this long after it was harvested.
const TOOL_EXPIRES_AFTER: Duration = Duration::from_hours(30 * 24);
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
    /// The runner's own tool folder, read-write, with `RUNNER_TOOL_CACHE` and
    /// `AGENT_TOOLSDIRECTORY`.
    Tools,
    /// Each store unit over its mount point in the runner's tool cache (#365), through a writable
    /// overlay of the runner's own (#377).
    Units,
}

/// The parts a runner gets, in order: a runner sharing the Docker socket (`shared`) already keeps
/// its tool cache in `<work folder>/_tool`, so it gets no own tool folder, only the units mounted
/// there. The one place this is decided, for both [`RunnerCache::runner_args`] and Start.
fn mounts(shared: bool) -> &'static [Mount] {
    if shared {
        &[Mount::Archives, Mount::Units]
    } else {
        &[Mount::Archives, Mount::Tools, Mount::Units]
    }
}

/// A runner's tool cache: `host`, the folder on the host that holds the units' mount points, and
/// `target`, the same folder as the runner container sees it.
struct ToolRoot {
    host: PathBuf,
    target: String,
    /// The runner's overlay folder on the host, `tools/overlays/<environment>`: each unit's upper
    /// and work folders (#377).
    overlays: PathBuf,
    /// The runner's environment, which labels its overlay volumes.
    environment: String,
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

/// What Cleanup reads from a runner for the cache: its tool cache to harvest, its worker log, and
/// its work folder, whose checkouts name the Go versions the job asked for (#378).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CleanupSources {
    /// The folder holding `<tool>/<version>/<arch>`, when the runner had one the agent gave it.
    pub tool_cache: Option<PathBuf>,
    /// The work folder on the host, for a runner sharing the Docker socket.
    pub work: Option<PathBuf>,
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
    let work = child_of(work_root);
    CleanupSources {
        tool_cache: work
            .as_ref()
            .map(|work| work.join("_tool"))
            .or_else(|| child_of(&tools_root)),
        work,
        worker_log: child_of(runners_root).map_or(WorkerLog::Container, |root| {
            WorkerLog::Host(root.join("_diag"))
        }),
    }
}

/// A finished tool in a runner's tool cache: `<tool>/<version>/<arch>`.
pub(crate) struct FinishedTool {
    pub(crate) tool: String,
    pub(crate) version: String,
    pub(crate) arch: String,
}

impl FinishedTool {
    /// The tool whose marker is at `<tool>/<version>/<arch>.complete`, when the store takes its
    /// names and its `<arch>` is not read as a unit.
    fn at_marker(marker: &str) -> Option<Self> {
        let mut parts = marker.strip_suffix(MARKER)?.split('/');
        let (tool, version, arch) = (parts.next()?, parts.next()?, parts.next()?);
        (parts.next().is_none()
            && [tool, version, arch].into_iter().all(plain_name)
            && !arch.ends_with(UNIT))
        .then(|| Self {
            tool: tool.to_owned(),
            version: version.to_owned(),
            arch: arch.to_owned(),
        })
    }

    /// The name of its marker, beside `<arch>`.
    pub(crate) fn marker(&self) -> String {
        format!("{}{MARKER}", self.arch)
    }
}

fn runner_tools_root(root: &Path) -> PathBuf {
    root.join("tools").join("runners")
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

/// A tool-store unit, `<tool>/<version>/<arch>.unit`, and its manifest; or, for the conversion
/// only, an entry of the layout before #365, `<tool>/<version>/<arch>` and `<arch>.sha256`.
struct StoreEntry {
    /// `<tool>/<version>/<arch>`, for log lines.
    name: String,
    tool: String,
    version: String,
    arch: String,
    dir: PathBuf,
    manifest: PathBuf,
}

impl StoreEntry {
    fn bytes(&self) -> u64 {
        verified_tree::entry_bytes(&self.dir, &self.manifest)
    }

    /// The unit's path relative to the store, `<tool>/<version>/<arch>.unit`: the name its
    /// eviction records.
    fn relative(&self) -> String {
        format!("{}/{}/{}{UNIT}", self.tool, self.version, self.arch)
    }

    /// The unit's folder as it is now, to tell later whether it is still the same one: a harvest
    /// that replaced an evicted unit made a new folder.
    fn identity(&self) -> Option<fs::Metadata> {
        fs::symlink_metadata(&self.dir)
            .ok()
            .filter(fs::Metadata::is_dir)
    }
}

/// The runner cache of one agent. Clones share everything: the lock, the queue of archives to
/// build and the image of the last runner that got the cache.
#[derive(Clone)]
pub struct RunnerCache {
    root: PathBuf,
    max_bytes: u64,
    upstream: String,
    /// Held shared by Start from listing the store units it mounts until `docker start` has set up
    /// those mounts, so no unit is moved out of the store between being named and being mounted,
    /// by Start's check of the archives while it hashes one, and by the pass while it re-hashes one
    /// unit. Held exclusively, one entry at a time, to evict (move a unit into `evicted/`, delete
    /// an archive, Start's check included), to convert a store entry of the layout before #365, to
    /// rename a harvest or a built archive into place and to record an archive's use, while the
    /// pass checks an archive, and while the hourly pass lists the containers and moves stale
    /// runner folders aside. Never across a whole re-hash, so a Start waits for one entry at most.
    /// Tokio's lock is not re-entrant: Start checks the archives, which may take the exclusive
    /// side, before it takes the shared side it keeps, never under it.
    lock: Arc<RwLock<()>>,
    /// The image of the last GitHub runner started with the cache: a throwaway container from it
    /// removes what a root job left in a runner's folder.
    image: Arc<StdMutex<Option<String>>>,
    queue: Arc<StdMutex<Queue>>,
    /// Held while `go-requests` is read or rewritten (#378).
    go_requests: Arc<StdMutex<()>>,
    /// Whether the Go prefetch is on, so Cleanup records the Go versions jobs ask for (#378).
    go_prefetch: bool,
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
            lock: Arc::new(RwLock::new(())),
            image: Arc::new(StdMutex::new(None)),
            queue: Arc::new(StdMutex::new(Queue::default())),
            go_requests: Arc::new(StdMutex::new(())),
            go_prefetch: false,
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

    /// `<runner-cache>/tools/overlays`, whose direct children are runners' overlay folders (#377).
    pub(crate) fn overlays_root(&self) -> PathBuf {
        self.root.join("tools").join("overlays")
    }

    /// The overlay folder of the runner of `environment`: `<tool>/<version>/upper` and `work` for
    /// each unit it gets. A job's writes into a unit land in its `upper`, owned by the job's uid,
    /// so it is removed like a runner's tool folder.
    pub(crate) fn runner_overlays(&self, environment: PreparedEnvironmentId) -> PathBuf {
        self.overlays_root().join(environment.to_string())
    }

    fn staging(&self) -> PathBuf {
        self.root.join("staging")
    }

    fn removing(&self) -> PathBuf {
        self.root.join("removing")
    }

    fn evicted(&self) -> PathBuf {
        self.root.join("evicted")
    }

    /// What `docker create` gives a GitHub runner, as adjacent flag/value pairs: the action
    /// archives read-only at `/gridops-runner-cache/actions` with
    /// `ACTIONS_RUNNER_ACTION_ARCHIVE_CACHE`; unless the runner shares the Docker socket (`shared`),
    /// its own tool folder read-write at `/gridops-runner-cache/tools` with `RUNNER_TOOL_CACHE` and
    /// `AGENT_TOOLSDIRECTORY`; then each store unit of the host's arch that has its manifest,
    /// sorted by `<tool>/<version>`, bind-mounted read-only (`readonly`, which holds for a root
    /// job too) at `<root>/<tool>/<version>` (#365). `<root>` is `/gridops-runner-cache/tools`, or
    /// for a runner sharing the socket its tool cache `<work folder>/_tool`, whose variables
    /// `shared_socket_args` sets. Every mount uses `--mount`, so the daemon never creates a
    /// missing source as root. Lists the store but hashes nothing: the hourly pass verifies it, and
    /// no job can write it.
    /// Start builds its arguments from the same decision, dropping a part it could not set up.
    pub fn runner_args(&self, environment: PreparedEnvironmentId, shared: bool) -> Vec<String> {
        let work =
            shared.then(|| PathBuf::from(gridops_core::fleet::shared_work_folder(environment)));
        self.args(environment, work.as_deref(), |_, _, _| true)
    }

    /// The arguments of every part [`mounts`] gives the runner whose work folder is `work` (when it
    /// shares the socket) and for which `set_up` answers true.
    fn args(
        &self,
        environment: PreparedEnvironmentId,
        work: Option<&Path>,
        mut set_up: impl FnMut(Mount, &ToolRoot, &[StoreEntry]) -> bool,
    ) -> Vec<String> {
        let root = self.tool_root(environment, work);
        let units = self.mountable_units();
        mounts(work.is_some())
            .iter()
            .filter(|&&mount| set_up(mount, &root, &units))
            .flat_map(|&mount| self.mount_args(mount, &root, &units))
            .collect()
    }

    /// The tool cache of the runner whose work folder is `work` (when it shares the socket):
    /// `<work>/_tool`, the same path on the host and in the container; else its own folder,
    /// `tools/runners/<environment>`, seen at `/gridops-runner-cache/tools`.
    fn tool_root(&self, environment: PreparedEnvironmentId, work: Option<&Path>) -> ToolRoot {
        let (host, target) = match work {
            Some(work) => {
                let host = work.join("_tool");
                let target = host.display().to_string();
                (host, target)
            }
            None => (self.runner_tools(environment), TOOLS_TARGET.to_owned()),
        };
        ToolRoot {
            host,
            target,
            overlays: self.runner_overlays(environment),
            environment: environment.to_string(),
        }
    }

    fn mount_args(&self, mount: Mount, root: &ToolRoot, units: &[StoreEntry]) -> Vec<String> {
        match mount {
            Mount::Archives => self.archive_args(),
            Mount::Tools => vec![
                "--mount".into(),
                format!(
                    "type=bind,source={},target={TOOLS_TARGET}",
                    root.host.display()
                ),
                "-e".into(),
                format!("RUNNER_TOOL_CACHE={TOOLS_TARGET}"),
                "-e".into(),
                format!("AGENT_TOOLSDIRECTORY={TOOLS_TARGET}"),
            ],
            Mount::Units => units
                .iter()
                .flat_map(|unit| ["--mount".into(), unit_mount(unit, root)])
                .collect(),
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

    /// The shared side of the lock (see the field).
    pub(crate) async fn reading(&self) -> RwLockReadGuard<'_, ()> {
        self.lock.read().await
    }

    /// The exclusive side of the lock (see the field).
    pub(crate) async fn writing(&self) -> RwLockWriteGuard<'_, ()> {
        self.lock.write().await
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
        verified_tree::new_staging(&self.staging(), kind)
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
        let _held = self.writing().await;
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
            let _held = self.writing().await;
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

    /// Start's check of every archive before a runner is created, one at a time, before Start
    /// takes the shared lock it keeps (the lock is not re-entrant): an archive whose SHA-256 does
    /// not match its `.sha256`, that cannot be read, or that has no `.sha256`, is deleted, so the
    /// runner downloads that action from GitHub itself. Its next worker log names it again, which
    /// queues it to be built afresh. Each archive is hashed under the shared lock, so one Start's
    /// check never waits for another's `docker start`, and deleted under the exclusive lock, only
    /// if it is still the same file: an archive built meanwhile is kept.
    pub(crate) async fn verify_archives(&self) {
        for archive in self.archives() {
            let held = self.reading().await;
            let Ok(identity) = fs::symlink_metadata(&archive.path) else {
                continue;
            };
            let reason = check_archive(&archive).await;
            drop(held);
            if let Some(reason) = reason {
                let _held = self.writing().await;
                if still_is(&archive.path, &identity) {
                    evict_archive(&archive, reason);
                }
            }
        }
    }
}

/// The tool store.
impl RunnerCache {
    /// Every folder two levels under the store's `<tool>/<version>/`, read as a unit (`unit`: its
    /// name ends in `.unit`) or as an entry of the layout before #365 (not `unit`), with the path
    /// its manifest has or would have. Links are never followed.
    fn store_folders(&self, unit: bool) -> Vec<StoreEntry> {
        let mut found = Vec::new();
        for tool in children(&self.store()) {
            for version in children(&tool).into_iter().filter(|path| is_real_dir(path)) {
                for dir in children(&version)
                    .into_iter()
                    .filter(|path| is_real_dir(path))
                {
                    let (Some(tool_name), Some(version_name), Some(dir_name)) =
                        (file_name(&tool), file_name(&version), file_name(&dir))
                    else {
                        continue;
                    };
                    let arch = match (dir_name.strip_suffix(UNIT), unit) {
                        (Some(arch), true) => arch.to_owned(),
                        (None, false) => dir_name,
                        _ => continue,
                    };
                    found.push(StoreEntry {
                        name: format!("{tool_name}/{version_name}/{arch}"),
                        tool: tool_name,
                        version: version_name,
                        manifest: with_suffix(&dir, ".sha256"),
                        arch,
                        dir,
                    });
                }
            }
        }
        found
    }

    /// Every unit of the store, with the path its manifest has or would have.
    fn store_entries(&self) -> Vec<StoreEntry> {
        self.store_folders(true)
    }

    /// The units a runner gets mounted, sorted by `<tool>/<version>`: each of the host's arch
    /// (as Node's `os.arch()` names it, so at most one per version), whose tool and version names
    /// the store takes (so no `,` reaches a `--mount` value), and that has its manifest. One
    /// without a manifest (a crash between a harvest's two renames, or an eviction that could not
    /// move it aside) is left for the hourly pass.
    fn mountable_units(&self) -> Vec<StoreEntry> {
        let arch = crate::probe::architecture_name();
        let mut units: Vec<StoreEntry> = self
            .store_entries()
            .into_iter()
            .filter(|unit| {
                unit.arch == arch
                    && plain_name(&unit.tool)
                    && plain_name(&unit.version)
                    && fs::symlink_metadata(&unit.manifest).is_ok_and(|metadata| metadata.is_file())
            })
            .collect();
        units
            .sort_by(|left, right| (&left.tool, &left.version).cmp(&(&right.tool, &right.version)));
        units
    }

    /// Harvest from a cleaned-up runner's tool cache (the folder holding `<tool>/<version>/<arch>`,
    /// in the host's view, where the units' mounts do not exist): each entry with its
    /// `<arch>.complete` marker, and whose unit the store does not have, is copied, never following
    /// a link, while every file is hashed, into an agent-owned staging folder; there it becomes a
    /// unit, the files as `<arch>/` beside an empty `<arch>.complete`; its manifest is written; and
    /// both are renamed into the store under the exclusive lock. An empty mount point has no
    /// marker, so it is never taken; a container job's own download of a stored version is
    /// skipped, as is an `<arch>` ending in `.unit`. An entry holding an absolute link, a link that
    /// resolves outside it, or anything that is not a file, folder or link is refused whole.
    /// Answers how many units were stored. Run after `docker rm`, so no process of the job can
    /// still write.
    pub async fn harvest(&self, tool_cache: &Path) -> Result<usize> {
        let mut stored = 0;
        if !is_real_dir(tool_cache) {
            return Ok(stored);
        }
        for (tool, version, arch, entry) in complete_entries(tool_cache) {
            if self.stores(&tool, &version, &arch) {
                continue;
            }
            let name = format!("{tool}/{version}/{arch}");
            let folder = self.store().join(&tool).join(&version);
            let target = folder.join(format!("{arch}{UNIT}"));
            let manifest = with_suffix(&target, ".sha256");
            let staging = self.new_staging("harvest").with_context(|| {
                format!("creating a staging folder in {}", self.staging().display())
            })?;
            let (source, staged, unit_arch) = (entry.clone(), staging.clone(), arch.clone());
            let copied = tokio::task::spawn_blocking(move || {
                stage_harvest(&source, &staged, &[])?;
                stage_unit(&staged, &unit_arch).map_err(CopyError::Target)
            })
            .await
            .unwrap_or_else(|error| Err(CopyError::Target(io::Error::other(error))));
            match copied {
                Ok(()) => {
                    let _held = self.writing().await;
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
                            // Under the exclusive lock, and with no manifest: no Start named it.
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

    /// Whether the store has the tool: its unit, or an entry of the layout before #365 the
    /// conversion has not reached.
    fn stores(&self, tool: &str, version: &str, arch: &str) -> bool {
        let folder = self.store().join(tool).join(version);
        let unit = folder.join(format!("{arch}{UNIT}"));
        [&unit, &with_suffix(&unit, ".sha256"), &folder.join(arch)]
            .iter()
            .any(|path| fs::symlink_metadata(path).is_ok())
    }

    /// Of the finished tools whose `markers` (`<tool>/<version>/<arch>.complete`) a runner's tool
    /// cache holds, those [`Self::harvest`] would take: for a tool cache the agent cannot read
    /// itself (#414), so only those are copied out for the harvest.
    pub(crate) fn tools_to_harvest<'a>(
        &self,
        markers: impl Iterator<Item = &'a str>,
    ) -> Vec<FinishedTool> {
        markers
            .filter_map(FinishedTool::at_marker)
            .filter(|tool| !self.stores(&tool.tool, &tool.version, &tool.arch))
            .collect()
    }

    /// Converts the store's entries of the layout before #365 (`<tool>/<version>/<arch>/` beside
    /// `<arch>.sha256`, which no runner ever mounted) into units, one at a time under the exclusive
    /// lock, by renames on one file system, copying nothing: makes `<arch>.unit/`, renames
    /// `<arch>/` into it, writes the empty `<arch>.complete`, and renames the manifest to
    /// `<arch>.unit.sha256` last, so a unit is never listed by a manifest before it is whole. The
    /// manifest lists `<arch>/` as before, so the unit verifies against it unchanged. An entry that
    /// cannot be converted (no manifest, a name the store does not take, a unit already there, or
    /// a rename that fails) is deleted in place and counted in `summary` as an eviction. The agent
    /// runs it at start, so Starts mount the store from then on, and each hourly pass runs it again.
    pub(crate) async fn convert_old_entries(&self, summary: &mut PassSummary) {
        let mut converted = 0_usize;
        for entry in self.store_folders(false) {
            let _held = self.writing().await;
            if !is_real_dir(&entry.dir) {
                continue;
            }
            let bytes = entry.bytes();
            match convert(&entry) {
                Ok(()) => converted += 1,
                Err(error) => {
                    verified_tree::remove_entry(&entry.dir, &entry.manifest);
                    summary.add(bytes);
                    tracing::info!(
                        "Runner cache: evicted the tool {} of the layout before #365, {bytes} bytes freed: it could not become a unit: {error}",
                        entry.name
                    );
                }
            }
        }
        if converted > 0 {
            tracing::info!(
                "Runner cache: converted {converted} tools of the layout before #365 into units in {}, copying nothing",
                self.store().display()
            );
        }
    }

    /// [`Self::convert_old_entries`], for the agent's start: a host upgraded from the layout before
    /// #365 mounts its tools from the first Start on, not only after the first hourly pass.
    pub async fn convert_old_store(&self) {
        self.convert_old_entries(&mut PassSummary::default()).await;
    }
}

/// Start and the runner's own folders.
impl RunnerCache {
    /// Start's part, with the shared lock held by the caller until `docker start` has set up the
    /// mounts: creates `actions/` (mounted read-only, so it must exist), the runner's own tool
    /// folder unless it shares the socket (`work` is then its work folder), and the mount point of
    /// each unit it gets, answering the arguments for what is there ([`Self::runner_args`]).
    /// Nothing is copied or moved. Never fails: a part that cannot be set up is logged and left
    /// out.
    pub(crate) fn start_args(
        &self,
        environment: PreparedEnvironmentId,
        work: Option<&Path>,
    ) -> Vec<String> {
        self.args(environment, work, |mount, root, units| {
            self.set_up(mount, root, units, make_mount_points)
        })
    }

    /// [`Self::start_args`] for a work folder the agent cannot write itself (#414): the caller has
    /// made [`Self::mount_points`] there, under the same shared lock.
    pub(crate) fn start_args_with_mount_points_made(
        &self,
        environment: PreparedEnvironmentId,
        work: &Path,
    ) -> Vec<String> {
        self.args(environment, Some(work), |mount, root, units| {
            self.set_up(mount, root, units, |_, _| Ok(()))
        })
    }

    /// The folders [`Self::start_args`] makes in the tool cache of a runner whose work folder is
    /// `work`, each after its parent and mode 0777.
    pub(crate) fn mount_points(
        &self,
        environment: PreparedEnvironmentId,
        work: &Path,
    ) -> Vec<PathBuf> {
        let root = self.tool_root(environment, Some(work)).host;
        mount_points(&root, &self.mountable_units())
    }

    /// Creates what `mount` needs on the host for Start, the units' mount points with
    /// `make_mount_points`, answering whether it is there.
    fn set_up(
        &self,
        mount: Mount,
        root: &ToolRoot,
        units: &[StoreEntry],
        make_mount_points: impl FnOnce(&Path, &[StoreEntry]) -> io::Result<()>,
    ) -> bool {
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
            Mount::Tools => match shared_folder(&self.runner_tools_root(), &root.host) {
                Ok(()) => true,
                Err(error) => {
                    tracing::warn!(
                        "Runner cache: could not create the runner tool folder {}: {error}; the runner starts without cached tools",
                        root.host.display()
                    );
                    false
                }
            },
            Mount::Units => match make_mount_points(&root.host, units)
                .and_then(|()| make_overlay_folders(&self.overlays_root(), root, units))
            {
                Ok(()) => true,
                Err(error) => {
                    tracing::warn!(
                        "Runner cache: could not make the tool cache's mount points in {}: {error}; the runner starts without cached tools",
                        root.host.display()
                    );
                    false
                }
            },
        }
    }

    /// The runner's own tool folder and overlay folder, those that exist: to remove after a failed
    /// Start.
    pub(crate) fn runner_tools_present(&self, environment: PreparedEnvironmentId) -> Vec<PathBuf> {
        [
            self.runner_tools(environment),
            self.runner_overlays(environment),
        ]
        .into_iter()
        .filter(|folder| is_real_dir(folder))
        .collect()
    }
}

/// The hourly pass. The Docker side, the container listing, is [`crate::docker::check_runner_cache`].
impl RunnerCache {
    /// Re-hashes every archive and tool-store unit, evicting those that do not match
    /// (`hash-mismatch`; a unit also when it holds anything but `<arch>/` and its marker) or have
    /// nothing recorded (`no-manifest`), archives not looked up for 14 days (`unused`; with no
    /// `.used`, 14 days after they were built: `expired`), and units harvested over 30 days ago
    /// (`expired`). Also removes orphan `.sha256` and `.used` files, orphan manifests, empty
    /// folders and stale staging. An archive is checked under the exclusive lock; a unit is
    /// re-hashed under the shared lock, so a Start never waits for its hash, and evicted
    /// ([`Self::evict`]) under the exclusive lock, only if it is still the same unit. Jobs cannot
    /// write the store (it is mounted read-only), so this is its only re-hash.
    pub(crate) async fn verify_and_expire(&self, summary: &mut PassSummary) {
        let now = SystemTime::now();
        for archive in self.archives() {
            let _held = self.writing().await;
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
            let held = self.reading().await;
            let Some(identity) = entry.identity() else {
                continue;
            };
            let reason = if !entry.manifest.is_file() {
                Some(Reason::NoManifest)
            } else if modified(&entry.manifest)
                .is_ok_and(|harvested| older_than(now, harvested, TOOL_EXPIRES_AFTER))
            {
                Some(Reason::Expired)
            } else {
                let (dir, arch, manifest) = (
                    entry.dir.clone(),
                    entry.arch.clone(),
                    entry.manifest.clone(),
                );
                match tokio::task::spawn_blocking(move || verify_unit(&dir, &arch, &manifest)).await
                {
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
            drop(held);
            if let Some(reason) = reason {
                let _held = self.writing().await;
                if still_is(&entry.dir, &identity) {
                    summary.add(self.evict(&entry, reason));
                }
            }
        }
        let _held = self.writing().await;
        self.sweep_orphans(now).await;
    }

    /// Companions with no archive, manifests with no unit (`<arch>.unit.sha256` with no
    /// `<arch>.unit/`), empty folders and stale staging.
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
        verified_tree::remove_stale_staging(&self.staging(), now).await;
    }

    /// Under the exclusive lock, with `owned` the environments that have a container of the agent (in any
    /// state): renames each runner tool folder older than an hour whose environment is not among
    /// them to `removing/`, answering how many. The caller then removes everything in `removing/`
    /// outside the lock ([`Self::removal_leftovers`]).
    pub(crate) fn move_stale_runner_tools_aside(
        &self,
        owned: &HashSet<String>,
    ) -> io::Result<usize> {
        let mut moved = 0;
        for (root, kind) in [
            (self.runner_tools_root(), "tool folder"),
            (self.overlays_root(), "overlay folder"),
        ] {
            moved += verified_tree::move_stale_aside(&root, &self.removing(), owned, |folder| {
                tracing::info!(
                    "Runner cache: removing the {kind} {}: no container of its runner, and older than an hour",
                    folder.display()
                );
            })?;
        }
        Ok(moved)
    }

    /// Everything in `removing/`: runner folders moved aside, this pass or an earlier one whose
    /// removal did not finish.
    pub(crate) fn removal_leftovers(&self) -> Vec<PathBuf> {
        children(&self.removing())
    }

    /// Over the limit, evicts action archives least recently used first, then tool units oldest
    /// harvest first, until under 90% of it (`over-cap`). Only `actions/` and `tools/store/` are
    /// measured and evicted from: runners' own folders, staging and evicted units still mounted
    /// (`evicted/`) never count, and nothing outside `runner-cache/` is ever touched.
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
            // Identities are read with the listing: an archive rebuilt or a tool harvested again
            // under the same name before the lock is held is the new one, and it is kept.
            let mut archives: Vec<(SystemTime, Archive, std::fs::Metadata)> = self
                .archives()
                .into_iter()
                .filter_map(|archive| {
                    let identity = std::fs::symlink_metadata(&archive.path).ok()?;
                    Some((
                        archive
                            .last_use()
                            .map_or(SystemTime::UNIX_EPOCH, |(at, _)| at),
                        archive,
                        identity,
                    ))
                })
                .collect();
            archives.sort_by_key(|(at, _, _)| *at);
            for (_, archive, identity) in archives {
                if used <= target {
                    break;
                }
                let _held = self.writing().await;
                if archive.path.is_file() && still_is(&archive.path, &identity) {
                    let freed = evict_archive(&archive, Reason::OverCap);
                    used = used.saturating_sub(freed);
                    summary.add(freed);
                }
            }
            let mut tools: Vec<(SystemTime, StoreEntry, std::fs::Metadata)> = self
                .store_entries()
                .into_iter()
                .filter_map(|entry| {
                    let identity = entry.identity()?;
                    Some((
                        modified(&entry.manifest).unwrap_or(SystemTime::UNIX_EPOCH),
                        entry,
                        identity,
                    ))
                })
                .collect();
            tools.sort_by_key(|(at, _, _)| *at);
            for (_, entry, identity) in tools {
                if used <= target {
                    break;
                }
                let _held = self.writing().await;
                if is_real_dir(&entry.dir) && still_is(&entry.dir, &identity) {
                    let freed = self.evict(&entry, Reason::OverCap);
                    used = used.saturating_sub(freed);
                    summary.add(freed);
                }
            }
        }
        summary.used_bytes = used;
    }
}

/// Eviction (#365, as #357 does for the Playwright cache): a unit leaves the store at once, its
/// files only once no runner mounts them.
impl RunnerCache {
    /// With the exclusive lock held by the caller: takes `entry` out of the store, logging why, and
    /// answers its bytes. Its unit is renamed into `evicted/<tool>/<version>/<arch>.unit-<id>` and
    /// its manifest deleted, so no new Start mounts it. Nothing in it is deleted in place: a runner
    /// container may have it mounted, and a bind mount keeps referring to the renamed folder
    /// ([`Self::remove_unmounted_evictions`] deletes it later). A unit that cannot be moved aside
    /// stays in the store with no manifest, so no Start mounts it and the next pass tries again;
    /// then it answers 0.
    fn evict(&self, entry: &StoreEntry, reason: Reason) -> u64 {
        let bytes = entry.bytes();
        let moved = verified_tree::move_aside(&self.store(), &self.evicted(), &entry.relative());
        let _ = fs::remove_file(&entry.manifest);
        match moved {
            Ok(()) => {
                tracing::info!(
                    "Runner cache: evicted the tool {} ({}), {bytes} bytes out of the store; its files are deleted once no runner mounts them",
                    entry.name,
                    reason.as_str()
                );
                bytes
            }
            Err(error) => {
                tracing::warn!(
                    "Runner cache: evicted the tool {} ({}) but could not move its unit aside: {error}; it stays in the store with no manifest, so no runner gets it, and the next pass tries again",
                    entry.name,
                    reason.as_str()
                );
                0
            }
        }
    }

    /// The evicted units waiting in `evicted/`. Only the hourly pass adds to it.
    pub(crate) fn evictions(&self) -> Vec<Eviction> {
        verified_tree::evictions(&self.store(), &self.evicted(), 3)
    }

    /// Deletes each of `evictions` whose source (`tools/store/<tool>/<version>/<arch>.unit`) no
    /// container of the agent mounts. `mounted` holds the sources that a container of the agent,
    /// in any state, mounts, listed after `evictions` was: a container created since then mounts
    /// the store's current unit of that name, if any, never an evicted folder, so matching by
    /// path only ever keeps a folder longer. Needs no lock: only the pass that calls it evicts.
    /// Logs what it deleted and what still waits.
    pub(crate) async fn remove_unmounted_evictions(
        &self,
        evictions: Vec<Eviction>,
        mounted: &HashSet<PathBuf>,
    ) {
        let waiting = verified_tree::remove_unmounted(
            &self.evicted(),
            evictions,
            mounted,
            |eviction, removed| match removed {
                Ok(()) => tracing::info!(
                    "Runner cache: deleted the evicted tool {}: no runner mounts it any more",
                    eviction.name
                ),
                Err(error) => tracing::warn!(
                    "Runner cache: could not delete the evicted tool {} at {}: {error}",
                    eviction.name,
                    eviction.folder.display()
                ),
            },
        )
        .await;
        if waiting > 0 {
            tracing::info!(
                "Runner cache: {waiting} evicted tools wait in {} until no runner mounts them; they do not count against the limit",
                self.evicted().display()
            );
        }
    }
}

/// Makes the mount point of each of `units` in a runner's tool cache `root` on the host:
/// `<root>/`, `<root>/<tool>/` and `<root>/<tool>/<version>/`, each mode 0777 (a job of any uid
/// may download into them, or add a version), so Docker never makes one as root. On the host they
/// stay empty folders: a container job that sees them through the socket finds no marker.
fn make_mount_points(root: &Path, units: &[StoreEntry]) -> io::Result<()> {
    for folder in mount_points(root, units) {
        if let Some(parent) = folder.parent() {
            shared_folder(parent, &folder)?;
        }
    }
    Ok(())
}

/// The folders [`make_mount_points`] makes, each after its parent.
fn mount_points(root: &Path, units: &[StoreEntry]) -> Vec<PathBuf> {
    let mut folders = vec![root.to_path_buf()];
    for unit in units {
        let tool = root.join(&unit.tool);
        let version = tool.join(&unit.version);
        folders.extend([tool, version]);
    }
    folders
}

/// The `--mount` of `unit` at `<root>/<tool>/<version>` (#377): an anonymous volume of the local
/// driver that the daemon mounts as overlay, the unit read-only below and the runner's own
/// `upper` and `work` above, so a job may write into a cached tool (`npm install --global`,
/// `pip install` into a setup-python prefix) while the store itself is never written. The daemon
/// does the mount, so the agent needs no privilege; `volume-nocopy` keeps Docker from copying the
/// image's folder into it; the label lets the hourly pass find the volume and its unit. The `o`
/// option holds commas, so its field is quoted, as `--mount` reads CSV. A path that the option
/// cannot carry (a `,`, `:`, `"` or line break) falls back to the read-only bind of #365.
fn unit_mount(unit: &StoreEntry, root: &ToolRoot) -> String {
    let target = format!("{}/{}/{}", root.target, unit.tool, unit.version);
    let (upper, work) = overlay_folders(&root.overlays, unit);
    let paths = [unit.dir.as_path(), upper.as_path(), work.as_path()];
    let carried = paths.iter().all(|path| {
        path.to_str()
            .is_some_and(|path| !path.contains([',', ':', '"', '\n', '\r']))
    });
    if !carried {
        tracing::warn!(
            "Runner cache: the unit {} or its overlay has a path an overlay option cannot carry; it is mounted read-only",
            unit.dir.display()
        );
        return format!(
            "type=bind,source={},target={target},readonly",
            unit.dir.display()
        );
    }
    format!(
        "type=volume,target={target},volume-driver=local,volume-nocopy,volume-label={OVERLAY_LABEL}={},volume-opt=type=overlay,volume-opt=device=overlay,\"volume-opt=o=lowerdir={},upperdir={},workdir={}\"",
        root.environment,
        unit.dir.display(),
        upper.display(),
        work.display()
    )
}

/// The `upper` and `work` folders of `unit`'s overlay in a runner's overlay folder `overlays`.
fn overlay_folders(overlays: &Path, unit: &StoreEntry) -> (PathBuf, PathBuf) {
    let folder = overlays.join(&unit.tool).join(&unit.version);
    (folder.join("upper"), folder.join("work"))
}

/// Makes the `upper` and `work` folder of each of `units` in the runner's overlay folder, which
/// is a direct child of `overlays_root`. They hold nothing yet: the daemon mounts the overlay at
/// `docker start`.
fn make_overlay_folders(
    overlays_root: &Path,
    root: &ToolRoot,
    units: &[StoreEntry],
) -> io::Result<()> {
    fs::create_dir_all(overlays_root)?;
    for unit in units {
        let (upper, work) = overlay_folders(&root.overlays, unit);
        fs::create_dir_all(&upper)?;
        fs::create_dir_all(&work)?;
    }
    Ok(())
}

/// The lower folder of every overlay in Docker's `volume inspect` answer of the agent's
/// volumes, one `o` option per line (`lowerdir=<unit>,upperdir=…,workdir=…`): the units a
/// runner may still hold through an overlay (#377).
pub fn overlay_lower_folders(options: &str) -> Vec<PathBuf> {
    options
        .lines()
        .flat_map(|line| line.split(','))
        .filter_map(|option| option.trim().strip_prefix("lowerdir="))
        .flat_map(|lower| lower.split(':'))
        .filter(|lower| !lower.is_empty())
        .map(PathBuf::from)
        .collect()
}

/// Turns a staged harvest, `<staging>/entry` (the tool's files) beside `<staging>/manifest`, into
/// a staged unit: `<staging>/entry` becomes the folder holding the files as `<arch>/` beside an
/// empty `<arch>.complete`. The manifest still lists the files, as the unit's manifest does.
fn stage_unit(staging: &Path, arch: &str) -> io::Result<()> {
    let unit = staging.join("unit");
    fs::create_dir(&unit)?;
    fs::rename(staging.join("entry"), unit.join(arch))?;
    fs::write(unit.join(format!("{arch}{MARKER}")), "")?;
    fs::rename(&unit, staging.join("entry"))
}

/// The pass's check of the unit `dir`: it holds exactly `<arch>/`, a real folder that matches
/// `manifest`, and `<arch>.complete`, a regular file.
fn verify_unit(dir: &Path, arch: &str, manifest: &Path) -> Result<(), CopyError> {
    let mismatch = || CopyError::Source(Reason::HashMismatch);
    let marker = format!("{arch}{MARKER}");
    let mut names: Vec<String> = fs::read_dir(dir)
        .map_err(|_| mismatch())?
        .map(|entry| entry.map(|entry| entry.file_name().to_string_lossy().into_owned()))
        .collect::<io::Result<_>>()
        .map_err(|_| mismatch())?;
    names.sort();
    let mut wanted = [arch.to_owned(), marker.clone()];
    wanted.sort();
    let shaped = plain_name(arch)
        && names == wanted
        && is_real_dir(&dir.join(arch))
        && fs::symlink_metadata(dir.join(&marker)).is_ok_and(|metadata| metadata.is_file());
    if !shaped {
        return Err(mismatch());
    }
    verify_entry(&dir.join(arch), manifest)
}

/// Converts `entry`, of the layout before #365, into its unit (see
/// [`RunnerCache::convert_old_entries`]). On an error after the unit was made, the unit is
/// removed again; the caller deletes what is left of the entry.
fn convert(entry: &StoreEntry) -> io::Result<()> {
    let unit = with_suffix(&entry.dir, UNIT);
    let manifest = with_suffix(&unit, ".sha256");
    if !plain_name(&entry.arch) {
        return Err(io::Error::other("its arch is not a name the store takes"));
    }
    if !fs::symlink_metadata(&entry.manifest).is_ok_and(|metadata| metadata.is_file()) {
        return Err(io::Error::other("it has no manifest"));
    }
    if fs::symlink_metadata(&unit).is_ok() || fs::symlink_metadata(&manifest).is_ok() {
        return Err(io::Error::other("the store already has its unit"));
    }
    fs::create_dir(&unit)?;
    let moved = fs::rename(&entry.dir, unit.join(&entry.arch))
        .and_then(|()| fs::write(unit.join(format!("{}{MARKER}", entry.arch)), ""))
        .and_then(|()| fs::rename(&entry.manifest, &manifest));
    if moved.is_err() {
        let _ = remove_tree_blocking(&unit);
        let _ = fs::remove_file(&manifest);
    }
    moved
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

/// Every `<tool>/<version>/<arch>` folder under `tool_cache` that has its `<arch>.complete` file,
/// with plain names and an `<arch>` that does not end in `.unit` (so it is never read as a unit);
/// links are never followed.
fn complete_entries(tool_cache: &Path) -> Vec<(String, String, String, PathBuf)> {
    let mut found = Vec::new();
    for tool in children(tool_cache)
        .into_iter()
        .filter(|path| is_real_dir(path))
    {
        for version in children(&tool).into_iter().filter(|path| is_real_dir(path)) {
            for marker in children(&version) {
                let arch = file_name(&marker)
                    .and_then(|name| name.strip_suffix(MARKER).map(str::to_owned))
                    .filter(|arch| plain_name(arch) && !arch.ends_with(UNIT));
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

#[cfg(test)]
mod tests;
