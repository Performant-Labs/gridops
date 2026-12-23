//! The mirrors: one bare repository per GitHub repository, under
//! `<root>/mirrors/github.com/<owner>/<repo>.git`.
//!
//! A mirror starts shallow: while only depth-1 fetches reach it, each commit
//! a job asks for is fetched `--depth=1`. The first fetch that needs more
//! history (a full fetch, `deepen <n>`, an unshallow) makes it whole, once
//! (`git fetch --unshallow`, its shallow commits fetched again with it); from
//! then on every refresh is incremental, no `--depth`, so it fetches only
//! what is new and never makes the mirror shallow again. Whether it is
//! shallow is git's own state: it is while it has a `shallow` file. Every
//! refresh keeps what it fetched under a want ref (`refs/gridops/want/<oid>`),
//! and nothing else.
//!
//! A whole mirror can look whole on disk and still serve packs that lack
//! history (#315: a reachability bitmap written while it was shallow), so a
//! fetch that needs history is served only from a mirror verified since it
//! last changed. The check runs in the background and proves the pack a
//! client would get of every want ref ([`check`]). Until it passes, such
//! fetches go to GitHub; when it fails, the mirror is rebuilt beside the old
//! one and swapped in. A fetch that finds its mirror unverified waits for
//! the check, within the request limit, rather than go to GitHub (#385): a
//! job's fetch of a new commit changes the mirror, and the check takes
//! seconds. A check that passes is written into the mirror
//! ([`VERIFIED_MARKER`]) with a fingerprint of what history serving relies
//! on (its refs, its pack files, whether it is shallow), so after a restart a
//! mirror unchanged since its check is verified at once and only a changed
//! one is checked again. A warm-up that fetches into a whole mirror checks
//! it at once, so the next job finds it verified. No mirror writes or
//! reads a reachability bitmap ([`MIRROR_CONFIG`], [`UPLOAD_PACK_CONFIG`]).
//! The copy a check makes of its mirror goes beside it, or in memory up to an
//! amount set for that ([`super::memory`], #406).
//!
//! Each mirror has two locks. A refresh holds its `refresh` mutex, so one
//! runs at a time and concurrent jobs wait for it rather than start their
//! own. Serving, refreshing and checking hold its `access` lock shared;
//! maintenance (`git gc`, eviction) and a rebuild's swap hold it
//! exclusively.
//!
//! No job's fetch waits on its mirror past the request limit (#323): not for
//! the shared lock, not for a refresh another job or a warm-up runs, not for
//! the refresh it started itself. Past the limit the fetch goes to GitHub,
//! and the refresh carries on in the background under its own
//! [`REFRESH_TIMEOUT`], so the next fetch finds the mirror current. A fetch
//! waiting on a refresh that fails goes to GitHub at once and starts no
//! refresh of its own.
//!
//! A fetch needs history only for the commits and tags among its wants
//! (#385): a partial clone's on-demand fetch of the blobs it lacks is served
//! from a shallow or unverified mirror that has them. A refresh's `git fetch`
//! reads its refspecs from its stdin, so thousands of blobs fit, and one that
//! fails is tried again twice ([`RETRY_WAITS`]) before the fetch waiting on it
//! goes to GitHub. One whose connection to GitHub hangs while it is set up is
//! given a new one at once instead ([`super::connect`], #401).

use std::{
    collections::{HashMap, HashSet},
    ffi::OsStr,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};

use anyhow::{Context as _, Result};
use secrecy::{ExposeSecret as _, SecretString};
use tokio::{
    io::{AsyncRead, AsyncReadExt as _, AsyncWriteExt as _},
    process::{Child, ChildStdin, Command},
    sync::{OnceCell, OwnedRwLockReadGuard, OwnedRwLockWriteGuard, RwLock},
};

use super::{
    connect::{self, Hung},
    memory::{self, CheckMemory},
};

/// A refresh's transfer from the upstream that stays below this rate for the
/// stall limit is given up (`git`'s `http.lowSpeedLimit`): a slow first fetch
/// still runs to the end, a stalled one doesn't hold its job.
pub(super) const STALL_BYTES_PER_SECOND: u32 = 1_000;
/// The longest a refresh may take: a first fetch over a slow uplink is long.
/// A job's fetch waits for one at most the request limit
/// ([`Store::with_request_limit`]), which is never longer; past it the
/// refresh carries on in the background.
pub(super) const REFRESH_TIMEOUT: Duration = Duration::from_mins(60);
/// How long to wait before each attempt after the first at what the cache
/// fetches from GitHub, a refresh's `git fetch` and a fetch passed through
/// (#385): a fetch cut short on a lossy link is tried twice more.
pub(super) const RETRY_WAITS: [Duration; 2] = [Duration::from_secs(2), Duration::from_secs(8)];
/// How long one attempt at a refresh's `git fetch` goes on trying new
/// connections while each hangs, before it counts as failed (#401): as long
/// as libcurl let the one hung connection of an attempt hold it before.
const CONNECT_PATIENCE: Duration = Duration::from_secs(300);
/// How long a warm-up waits for a mirror's shared lock, which maintenance
/// may hold for a while, before it gives up until its next run.
const WARM_ACCESS_WAIT: Duration = Duration::from_secs(5);
/// The longest any other short git command may take.
const GIT_TIMEOUT: Duration = Duration::from_mins(2);
/// The longest each step of a mirror's check may take: making the pack of
/// its whole history and reading it back, then checking that copy.
const CHECK_TIMEOUT: Duration = Duration::from_mins(30);
/// How long a rebuild waits for the mirror's exclusive lock to swap the new
/// mirror in; past it, the new one is dropped and the next history fetch
/// starts another rebuild.
const SWAP_TIMEOUT: Duration = Duration::from_secs(30);
/// How long after a failed rebuild of a mirror the next may start, so a
/// rebuild that keeps failing does not download the history for every job.
const REBUILD_RETRY_AFTER: Duration = Duration::from_mins(10);
/// What git says just before the id of an object it cannot find: `fsck`'s
/// `missing <type> <oid>` and `invalid sha1 pointer <oid>`, the revision
/// walk's `Could not read <oid>`, and `bad object <oid>`.
const SAYS_MISSING: [&str; 4] = [
    "missing ",
    "Could not read ",
    "invalid sha1 pointer ",
    "bad object ",
];
/// The most lines of git's output a failed check repeats.
const SAID_LINES: usize = 4;
/// Touched whenever a mirror serves or is refreshed: its last use, for
/// eviction, across restarts.
pub(super) const USED_MARKER: &str = "gridops-used";
/// The file in a mirror that records its last passing check (#385): the
/// [`fingerprint`] the mirror had then. A mirror whose fingerprint still
/// matches is verified after a restart.
pub(super) const VERIFIED_MARKER: &str = "gridops-verified";
/// Where a refresh keeps each commit it fetched.
pub(super) const WANT_REFS: &str = "refs/gridops/want/";
/// The prefixes of the directories the store keeps beside the mirrors while
/// it works, none ending in `.git`, so nothing takes one for a mirror: a new
/// mirror being made, a check's scratch repository, a mirror a rebuild
/// replaced.
pub(super) const WORK_PREFIXES: [&str; 3] = [CREATING, VERIFYING, REPLACED];
const CREATING: &str = ".creating-";
const VERIFYING: &str = ".verifying-";
const REPLACED: &str = ".replaced-";

/// The mirror of `owner/repo` under `root`, or `None` when either name is
/// outside GitHub's character set or could leave the cache (`.`, `..`).
/// Every mirror path is built here.
pub fn mirror_path(root: &Path, owner: &str, repo: &str) -> Option<PathBuf> {
    let owner_ok = valid(owner, |c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    let repo_ok = valid(repo, |c| {
        c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.'
    }) && repo != "."
        && !repo.contains("..");
    (owner_ok && repo_ok).then(|| {
        root.join("mirrors")
            .join("github.com")
            .join(owner)
            .join(format!("{repo}.git"))
    })
}

fn valid(name: &str, allowed: impl Fn(char) -> bool) -> bool {
    !name.is_empty() && name.len() <= 100 && !name.starts_with('-') && name.chars().all(allowed)
}

/// Settings every `git upload-pack` on a mirror runs with, old mirrors and
/// new, so it takes every argument [`super::protocol`] lets through: any
/// object may be asked for by id, as GitHub allows; a fetch may be filtered;
/// `sideband-all` is accepted (without the setting upload-pack dies on it).
/// No reachability bitmap is read, whatever the mirror holds (#315): one
/// written while the mirror was shallow leaves out the history behind its
/// shallow commits, and once the mirror is whole git trusts it. A mirror's
/// [`check`] makes its pack with these settings too.
const UPLOAD_PACK_CONFIG: [(&str, &str); 4] = [
    ("uploadpack.allowAnySHA1InWant", "true"),
    ("uploadpack.allowFilter", "true"),
    ("uploadpack.allowSidebandAll", "true"),
    ("pack.useBitmaps", "false"),
];

/// Settings every mirror's own config holds, written when the cache creates
/// a mirror and when it first uses one an earlier build created
/// ([`configure`]): no automatic gc or maintenance (maintenance runs gc
/// under the exclusive lock), any object may be asked for by id, as GitHub
/// allows, and no reachability bitmap is written or read (#315), whichever
/// git command runs on the mirror.
const MIRROR_CONFIG: [(&str, &str); 5] = [
    ("gc.auto", "0"),
    ("maintenance.auto", "false"),
    ("uploadpack.allowAnySHA1InWant", "true"),
    ("repack.writeBitmaps", "false"),
    ("pack.useBitmaps", "false"),
];

/// Why a mirror is not ready to answer a fetch: GitHub's to answer then.
pub(super) enum NotReady {
    /// Whether it holds the objects could not be read.
    Unreadable,
    /// The refresh failed (logged where it failed).
    RefreshFailed,
    /// After a refresh it still lacks an object asked for: a real miss.
    StillMissing,
    /// After a refresh it still lacks the history asked for.
    StillShallow,
    /// Its history has not been verified since it last changed; a check
    /// runs.
    Unverified,
    /// It failed its check and is being rebuilt.
    Rebuilding,
    /// It failed its check and so did its last rebuild; the next is due
    /// later.
    RebuildFailed,
    /// Its refresh did not end within the request limit; it carries on in
    /// the background (#323).
    OverLimit(Duration),
    /// Its upkeep held it past the request limit (#323).
    Busy(Duration),
    /// The check of its history did not end within the request limit; it
    /// carries on in the background (#385).
    CheckOverLimit(Duration),
}

impl std::fmt::Display for NotReady {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let fixed = match self {
            Self::OverLimit(limit) => {
                return write!(
                    f,
                    "the mirror's refresh took over the {limit:?} request limit; it carries on in the background"
                );
            }
            Self::Busy(limit) => {
                return write!(
                    f,
                    "the mirror's upkeep held it past the {limit:?} request limit"
                );
            }
            Self::CheckOverLimit(limit) => {
                return write!(
                    f,
                    "the check of the mirror's history took over the {limit:?} request limit; it carries on in the background"
                );
            }
            Self::Unreadable => "the mirror could not be read",
            Self::RefreshFailed => "refreshing the mirror failed",
            Self::StillMissing => "the mirror lacks an object asked for after a refresh",
            Self::StillShallow => "the mirror is still shallow after a refresh",
            Self::Unverified => "the mirror's history is not verified yet",
            Self::Rebuilding => "the mirror failed its check and is being rebuilt",
            Self::RebuildFailed => {
                "the mirror failed its check and rebuilding it failed; it is rebuilt again later"
            }
        };
        f.write_str(fixed)
    }
}

/// What a mirror holds of a fetch's wants ([`Store::lookup`]).
struct Found {
    /// The wants it lacks.
    missing: Vec<String>,
    /// Whether a commit or a tag is among the wants it has.
    commits: bool,
}

impl Found {
    /// Whether a fetch that `asked` for history beyond depth 1 needs it of
    /// the mirror: only when a want is a commit or a tag, or may be one,
    /// since the mirror lacks it (#385). Blobs and trees have no history.
    fn history(&self, asked: bool) -> bool {
        asked && (self.commits || !self.missing.is_empty())
    }
}

/// Whether a whole mirror's history may be served (#315). In memory only:
/// a mirror the agent has no record of, every mirror after a restart, is
/// not verified.
#[derive(Default)]
struct Verification {
    /// Counts the changes to what a history fetch relies on: every fetch
    /// into the mirror, and every upload-pack that failed on it.
    generation: u64,
    /// The generation the last check that passed ran at.
    verified: Option<u64>,
    /// A check is running.
    checking: bool,
    /// The last check failed: no history is served from the mirror until a
    /// rebuild replaces it.
    broken: bool,
    /// A rebuild is running.
    rebuilding: bool,
    /// When the last rebuild failed.
    rebuild_failed: Option<Instant>,
}

/// What a history fetch from a mirror that has every object it asks for
/// does next.
enum Next {
    /// It is served: the mirror is verified at its generation.
    Serve,
    /// It goes to GitHub, and a check of this generation starts.
    Verify(u64),
    /// It goes to GitHub, and a rebuild starts.
    Rebuild,
    /// It goes to GitHub, for this reason.
    Decline(NotReady),
}

/// Why a mirror failed its check.
enum Failure {
    /// It holds a reachability bitmap: this file.
    Bitmap(String),
    /// The pack a client would get of it lacks an object: the first git
    /// named, when it named one, and what git said.
    Incomplete {
        missing: Option<String>,
        said: String,
    },
    /// The check could not finish.
    Unchecked(anyhow::Error),
    /// The copy outgrew the memory held for it. Only of a check in memory,
    /// which then runs on disk ([`check`]).
    NoRoom,
}

impl From<anyhow::Error> for Failure {
    fn from(error: anyhow::Error) -> Self {
        Self::Unchecked(error)
    }
}

impl From<std::io::Error> for Failure {
    fn from(error: std::io::Error) -> Self {
        Self::Unchecked(error.into())
    }
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Bitmap(file) => write!(f, "it holds a reachability bitmap, {file}"),
            Self::Incomplete {
                missing: Some(oid), ..
            } => write!(f, "first missing object {oid}"),
            Self::Incomplete {
                missing: None,
                said,
            } => write!(f, "the pack it makes is incomplete: {said}"),
            Self::Unchecked(error) => write!(f, "the check could not finish: {error:#}"),
            Self::NoRoom => f.write_str("the copy outgrew the memory held for it"),
        }
    }
}

/// What a mirror holds, which decides how it is refreshed.
#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    /// No commit yet: just created, or everything in it expired.
    Empty,
    /// Some commits at depth 1.
    Shallow,
    /// The whole history of every commit in it.
    Whole,
}

/// A repository the cache mirrors.
#[derive(Clone)]
pub(super) struct Mirror {
    pub(super) owner: String,
    pub(super) repo: String,
    pub(super) path: PathBuf,
}

impl Mirror {
    /// `owner/repo` (a trailing `.git` dropped, as GitHub takes both) when
    /// both names are valid.
    pub(super) fn of(root: &Path, owner: &str, repo: &str) -> Option<Self> {
        let repo = repo.strip_suffix(".git").unwrap_or(repo);
        Some(Self {
            path: mirror_path(root, owner, repo)?,
            owner: owner.to_owned(),
            repo: repo.to_owned(),
        })
    }

    pub(super) fn name(&self) -> String {
        format!("{}/{}", self.owner, self.repo)
    }
}

/// A mirror's locks, and whether the cache has opened it.
pub(super) struct Locks {
    refresh: Arc<tokio::sync::Mutex<()>>,
    pub(super) access: Arc<RwLock<()>>,
    /// Set once [`Store::open`] has readied the mirror in this process.
    opened: OnceCell<()>,
    /// Counts the refreshes of the mirror that failed, each counted before
    /// it lets go of the `refresh` mutex: a fetch that sees it change while
    /// it waits goes to GitHub at once (#323).
    failed: AtomicU64,
    /// Counts the checks of the mirror that ended, passed or not: a fetch
    /// waiting on a check wakes when it changes (#385).
    checks: tokio::sync::watch::Sender<u64>,
}

/// Who a refresh is for, which decides the clocks it sets (#323).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum By {
    /// A job's fetch: the mirror counts as used now, for eviction.
    Job,
    /// A warm-up: what it fetched counts as served now, so tidy keeps it,
    /// but the mirror does not count as used, by eviction or by the
    /// warm-up's own window.
    Warm,
}

/// What a fetch waits on the mirror for, as the log line names it.
#[derive(Clone, Copy)]
enum Wait {
    /// Its shared lock, which maintenance holds while it tidies or evicts.
    Upkeep,
    /// A refresh, its own or another's.
    Refresh,
    /// A check of its history, its own or another's (#385).
    Check,
}

/// When a job last asked for a fetch of a mirror, and what it asked for
/// then and before, within the warm-up's window (#323). Only a job's fetch
/// writes it: never a warm-up or maintenance.
struct JobUse {
    mirror: Mirror,
    at: Instant,
    wants: HashMap<String, Instant>,
}

/// What the request path and the warm-up did with a mirror since the agent
/// started, for the log (#323 item 6).
#[derive(Default)]
struct Tally {
    /// Fetches that waited the request limit and went to GitHub.
    over_limit: u64,
    /// Warm-ups that ran to the end.
    warmed: u64,
    /// Warm-ups that failed.
    warm_failures: u64,
}

/// What a warm-up did with a mirror ([`Store::warm`]).
pub(super) enum Warmed {
    /// It fetched this many commits into it.
    Fetched(usize),
    /// It already held every tip.
    Current,
    /// A refresh ran, or its upkeep held it: nothing was done.
    Busy,
    /// It is gone (evicted): nothing was done.
    Gone,
}

pub(super) struct Store {
    pub(super) root: PathBuf,
    upstream: String,
    upstream_ca: Option<PathBuf>,
    /// See [`STALL_BYTES_PER_SECOND`].
    stall_limit: Duration,
    /// How long a `git fetch`'s connection may take to be set up (#401).
    connect_bound: Duration,
    /// The waits before a failed `git fetch` is tried again
    /// ([`RETRY_WAITS`]).
    retry_waits: Vec<Duration>,
    /// The longest a job's fetch waits on a mirror (#323).
    request_limit: Duration,
    /// The warm-up's window when it runs: how long a job's use of a mirror
    /// is remembered for it (#323).
    warm_window: Option<Duration>,
    /// Each mirror's last use by a job, within the warm-up's window.
    jobs: Mutex<HashMap<PathBuf, JobUse>>,
    /// What happened to each mirror, for the log.
    tallies: Mutex<HashMap<PathBuf, Tally>>,
    locks: Mutex<HashMap<PathBuf, Arc<Locks>>>,
    /// When each want ref of each mirror was last served or fetched.
    served: Mutex<HashMap<PathBuf, HashMap<String, Instant>>>,
    /// Mirrors refreshed since the last maintenance.
    refreshed: Mutex<HashSet<PathBuf>>,
    /// Whether each mirror's history may be served.
    verifications: Mutex<HashMap<PathBuf, Verification>>,
    /// The memory the checks' copies may go in; `None`: they go on disk
    /// (#406).
    check_memory: Option<Arc<CheckMemory>>,
    /// Want refs the agent has no record of count as served now.
    pub(super) started: Instant,
}

pub(super) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Store {
    pub(super) fn new(
        root: PathBuf,
        upstream: String,
        upstream_ca: Option<PathBuf>,
        stall_limit: Duration,
    ) -> Self {
        Self {
            root,
            upstream,
            upstream_ca,
            stall_limit,
            connect_bound: super::DEFAULT_CONNECT_BOUND,
            retry_waits: RETRY_WAITS.to_vec(),
            request_limit: super::DEFAULT_REQUEST_REFRESH_LIMIT,
            warm_window: None,
            jobs: Mutex::new(HashMap::new()),
            tallies: Mutex::new(HashMap::new()),
            locks: Mutex::new(HashMap::new()),
            served: Mutex::new(HashMap::new()),
            refreshed: Mutex::new(HashSet::new()),
            verifications: Mutex::new(HashMap::new()),
            check_memory: None,
            started: Instant::now(),
        }
    }

    /// The longest a job's fetch waits on a mirror, a refresh included,
    /// before it goes to GitHub (#323): `limit`, or [`REFRESH_TIMEOUT`] if
    /// that is shorter, since no refresh outlasts it. Zero: a fetch never
    /// waits for a refresh, which carries on in the background.
    #[must_use]
    pub(super) fn with_request_limit(mut self, limit: Duration) -> Self {
        self.request_limit = limit.min(REFRESH_TIMEOUT);
        self
    }

    /// Another bound on setting up a `git fetch`'s connection than
    /// [`super::DEFAULT_CONNECT_BOUND`] (#401).
    #[must_use]
    pub(super) fn with_connect_bound(mut self, bound: Duration) -> Self {
        self.connect_bound = bound;
        self
    }

    /// Other waits before a failed `git fetch` is tried again than
    /// [`RETRY_WAITS`]: one attempt more than there are waits.
    #[must_use]
    pub(super) fn with_retry_waits(mut self, waits: Vec<Duration>) -> Self {
        self.retry_waits = waits;
        self
    }

    /// Remembers each job's use of a mirror for `window`, for the warm-up
    /// (#323); without it nothing is remembered.
    #[must_use]
    pub(super) fn with_warm_window(mut self, window: Duration) -> Self {
        self.warm_window = Some(window);
        self
    }

    /// Puts the checks' copies of their mirrors in `memory` while there is
    /// room, instead of beside the mirrors (#406).
    #[must_use]
    pub(super) fn with_check_memory(mut self, memory: Arc<CheckMemory>) -> Self {
        self.check_memory = Some(memory);
        self
    }

    /// The locks of the mirror at `path`; one set per mirror for the life of
    /// the agent, so that every holder shares them.
    pub(super) fn locks(&self, path: &Path) -> Arc<Locks> {
        Arc::clone(
            lock(&self.locks)
                .entry(path.to_path_buf())
                .or_insert_with(|| {
                    Arc::new(Locks {
                        refresh: Arc::new(tokio::sync::Mutex::new(())),
                        access: Arc::new(RwLock::new(())),
                        opened: OnceCell::new(),
                        failed: AtomicU64::new(0),
                        checks: tokio::sync::watch::Sender::new(0),
                    })
                }),
        )
    }

    /// The exclusive `access` lock of the mirror at `path`, or `None` when a
    /// holder of its shared lock keeps it past `bound`.
    pub(super) async fn exclusive(
        &self,
        path: &Path,
        bound: Duration,
    ) -> Option<OwnedRwLockWriteGuard<()>> {
        let access = Arc::clone(&self.locks(path).access);
        tokio::time::timeout(bound, access.write_owned()).await.ok()
    }

    /// Readies the mirror at `path` on its first use in this process, as an
    /// earlier build may have left it: its config ([`MIRROR_CONFIG`]) and no
    /// reachability bitmap ([`configure`]). Once per mirror for the life of
    /// the agent; a mirror that is not there yet is readied when it is made.
    /// The caller holds the mirror's shared lock.
    pub(super) async fn open(&self, path: &Path) {
        let locks = self.locks(path);
        let _ = locks
            .opened
            .get_or_try_init(|| async {
                if !path.join("HEAD").is_file() {
                    return Err(());
                }
                if let Err(error) = configure(path).await {
                    tracing::warn!(
                        "Git cache: configuring the mirror {} failed: {error:#}",
                        path.display()
                    );
                }
                Ok(())
            })
            .await;
    }

    /// Holds `mirror` for serving, once it has every one of `wants` and,
    /// when the fetch needs history beyond depth 1 (`asked`), is not shallow and is
    /// verified: refreshed once with `credential` when it falls short, the
    /// refresh shared with every job that asks meanwhile. Otherwise why not
    /// (a failed refresh, a real miss, a check or a rebuild under way, the
    /// request limit reached): GitHub's to answer then.
    ///
    /// A fetch that asks for history needs it only for the commits and tags
    /// among its wants (#385): one the mirror answers with blobs and trees
    /// alone, as a partial clone's on-demand fetch of the blobs it lacks,
    /// is served from a shallow or unverified mirror as a depth-1 fetch is.
    /// A want the mirror lacks may be a commit, so it is fetched as the
    /// fetch asks.
    ///
    /// It waits on the mirror at most the request limit from its start, for
    /// the shared lock and for a refresh alike (#323). Past it, it answers
    /// at once, and a refresh it started carries on in the background. A
    /// refresh that fails while it waits answers it at once.
    pub(super) async fn ready(
        self: &Arc<Self>,
        mirror: &Mirror,
        wants: &[String],
        asked: bool,
        credential: Option<&SecretString>,
    ) -> Result<OwnedRwLockReadGuard<()>, NotReady> {
        let began = Instant::now();
        // The limit is at most REFRESH_TIMEOUT, so this cannot overflow.
        let deadline = tokio::time::Instant::from_std(began + self.request_limit);
        self.job_used(mirror, wants);
        let locks = self.locks(&mirror.path);
        // A refresh counted as failed from here on is one this fetch may
        // have waited on: it goes to GitHub then, without a refresh of its
        // own.
        let failed = locks.failed.load(Ordering::Acquire);
        let held = self
            .within(
                deadline,
                Arc::clone(&locks.access).read_owned(),
                mirror,
                Wait::Upkeep,
            )
            .await?;
        self.open(&mirror.path).await;
        let found = self.lookup(&mirror.path, wants).await?;
        let history = found.history(asked);
        if found.missing.is_empty() && !(history && shallow(&mirror.path)) {
            return self
                .servable(mirror, wants, history, credential, held, deadline)
                .await;
        }
        drop(held);
        // One refresh at a time per repository: a job that comes while one
        // runs waits for it, up to the limit, then finds the objects.
        let refreshing = self
            .within(
                deadline,
                Arc::clone(&locks.refresh).lock_owned(),
                mirror,
                Wait::Refresh,
            )
            .await?;
        if locks.failed.load(Ordering::Acquire) != failed {
            return Err(NotReady::RefreshFailed);
        }
        let held = self
            .within(
                deadline,
                Arc::clone(&locks.access).read_owned(),
                mirror,
                Wait::Upkeep,
            )
            .await?;
        let found = self.lookup(&mirror.path, wants).await?;
        let history = found.history(asked);
        let deepen = history && shallow(&mirror.path);
        if found.missing.is_empty() && !deepen {
            drop(refreshing);
            return self
                .servable(mirror, wants, history, credential, held, deadline)
                .await;
        }
        // Making a shallow mirror whole fetches the history of what it has;
        // the wants, though present, anchor that history under want refs.
        let fetch = if found.missing.is_empty() {
            wants.to_vec()
        } else {
            found.missing
        };
        // Its own task, so the jobs waiting on it still get it when the one
        // that started it gives up, and so it carries on in the background
        // when this fetch stops waiting at the limit: dropping the handle
        // detaches the task, it does not cancel it.
        let task = tokio::spawn({
            let (store, mirror, credential) =
                (Arc::clone(self), mirror.clone(), credential.cloned());
            async move {
                let began = Instant::now();
                let result = store
                    .refresh(&mirror, &fetch, history, credential.as_ref(), By::Job)
                    .await;
                drop(credential);
                // Logged here, whether or not a fetch still waits on it.
                if let Err(error) = &result {
                    tracing::warn!(
                        "Git cache: refreshing {} failed after {:.1}s: {error:#}",
                        mirror.name(),
                        began.elapsed().as_secs_f64()
                    );
                }
                drop(refreshing);
                (result.is_ok(), held)
            }
        });
        let (refreshed, held) = self
            .within(deadline, task, mirror, Wait::Refresh)
            .await?
            .map_err(|_| NotReady::RefreshFailed)?;
        if !refreshed {
            return Err(NotReady::RefreshFailed);
        }
        let found = self.lookup(&mirror.path, wants).await?;
        if !found.missing.is_empty() {
            return Err(NotReady::StillMissing);
        }
        let history = found.history(asked);
        if history && shallow(&mirror.path) {
            return Err(NotReady::StillShallow);
        }
        self.servable(mirror, wants, history, credential, held, deadline)
            .await
    }

    /// What `waiting` gives, if it gives it by `deadline`, a fetch of
    /// `mirror`'s waiting on it for `what`; otherwise the fetch has reached
    /// the request limit, which is logged and counted (#323), and `waiting`
    /// is dropped.
    async fn within<T>(
        &self,
        deadline: tokio::time::Instant,
        waiting: impl Future<Output = T>,
        mirror: &Mirror,
        what: Wait,
    ) -> Result<T, NotReady> {
        if let Ok(done) = tokio::time::timeout_at(deadline, waiting).await {
            return Ok(done);
        }
        let limit = self.request_limit;
        let times = self.tally(&mirror.path, |tally| {
            tally.over_limit += 1;
            tally.over_limit
        });
        match what {
            Wait::Refresh => {
                tracing::warn!(
                    "Git cache: a fetch of {} waited the {limit:?} request limit for its mirror's refresh; passing it to GitHub while the refresh carries on in the background ({times} time(s) since the agent started)",
                    mirror.name()
                );
                Err(NotReady::OverLimit(limit))
            }
            Wait::Upkeep => {
                tracing::warn!(
                    "Git cache: a fetch of {} waited the {limit:?} request limit for its mirror's upkeep; passing it to GitHub ({times} time(s) since the agent started)",
                    mirror.name()
                );
                Err(NotReady::Busy(limit))
            }
            Wait::Check => {
                tracing::warn!(
                    "Git cache: a fetch of {} waited the {limit:?} request limit for the check of its mirror's history; passing it to GitHub while the check carries on in the background ({times} time(s) since the agent started)",
                    mirror.name()
                );
                Err(NotReady::CheckOverLimit(limit))
            }
        }
    }

    /// Changes `mirror`'s tally with `change`, which answers what is logged.
    fn tally<T>(&self, path: &Path, change: impl FnOnce(&mut Tally) -> T) -> T {
        change(lock(&self.tallies).entry(path.to_path_buf()).or_default())
    }

    /// Records that a job asked `mirror` for `wants` now, for the warm-up's
    /// window, when the warm-up runs. Wants older than the window are
    /// forgotten here.
    fn job_used(&self, mirror: &Mirror, wants: &[String]) {
        let Some(window) = self.warm_window else {
            return;
        };
        let now = Instant::now();
        let mut jobs = lock(&self.jobs);
        let used = jobs.entry(mirror.path.clone()).or_insert_with(|| JobUse {
            mirror: mirror.clone(),
            at: now,
            wants: HashMap::new(),
        });
        used.at = now;
        used.wants.retain(|_, at| at.elapsed() <= window);
        used.wants
            .extend(wants.iter().map(|sha| (sha.clone(), now)));
    }

    /// The mirrors a job used within the warm-up's window, each with the
    /// commits jobs asked it for within it; the rest are forgotten.
    pub(super) fn job_uses(&self) -> Vec<(Mirror, HashSet<String>)> {
        let Some(window) = self.warm_window else {
            return Vec::new();
        };
        let mut jobs = lock(&self.jobs);
        jobs.retain(|_, used| used.at.elapsed() <= window);
        jobs.values_mut()
            .map(|used| {
                used.wants.retain(|_, at| at.elapsed() <= window);
                (used.mirror.clone(), used.wants.keys().cloned().collect())
            })
            .collect()
    }

    /// Fetches into `mirror` those of `tips` it lacks, for a warm-up
    /// (#323): with no credential, or with the whole `Authorization` value
    /// of the GitHub App's token, `credential`, which reaches `git` as a
    /// job's header does, through that one command's environment, and is
    /// not kept (#327); under its locks as a job's refresh is, at depth 1
    /// while it is shallow and incrementally once it is whole.
    /// Only when no refresh runs: a warm-up never queues behind one. A job
    /// that needs a refresh meanwhile waits on the warm-up as on any
    /// refresh, at most the request limit. A mirror that is gone is not
    /// made again.
    pub(super) async fn warm(
        self: &Arc<Self>,
        mirror: &Mirror,
        tips: &[String],
        credential: Option<&SecretString>,
    ) -> Result<Warmed> {
        let locks = self.locks(&mirror.path);
        let Ok(refreshing) = Arc::clone(&locks.refresh).try_lock_owned() else {
            return Ok(Warmed::Busy);
        };
        let Ok(held) =
            tokio::time::timeout(WARM_ACCESS_WAIT, Arc::clone(&locks.access).read_owned()).await
        else {
            return Ok(Warmed::Busy);
        };
        if !mirror.path.join("HEAD").is_file() {
            return Ok(Warmed::Gone);
        }
        self.open(&mirror.path).await;
        let missing = self
            .missing(&mirror.path, tips)
            .await
            .map_err(|why| anyhow::anyhow!("{why}"))?;
        if missing.is_empty() {
            return Ok(Warmed::Current);
        }
        self.refresh(mirror, &missing, false, credential, By::Warm)
            .await?;
        drop(held);
        drop(refreshing);
        // A whole mirror is checked now, so the next job's history fetch
        // finds it verified rather than wait for the check (#385).
        if !shallow(&mirror.path) {
            self.check_soon(mirror);
        }
        Ok(Warmed::Fetched(missing.len()))
    }

    /// Counts a warm-up of the mirror at `path` that ended, or failed:
    /// answers how many of those there were since the agent started.
    pub(super) fn warm_ended(&self, path: &Path, failed: bool) -> u64 {
        self.tally(path, |tally| {
            if failed {
                tally.warm_failures += 1;
                tally.warm_failures
            } else {
                tally.warmed += 1;
                tally.warmed
            }
        })
    }

    /// `held`, for serving a fetch from a mirror that has every object it
    /// asks for, when the fetch needs no `history` or the mirror is verified
    /// since it last changed. An unverified mirror is checked, and the fetch
    /// waits for the check until `deadline` (#385): a mirror that passes is
    /// served, one that fails goes to GitHub and is rebuilt in the
    /// background with the job's `credential`. After a restart a mirror
    /// unchanged since its last passing check is verified at once
    /// ([`VERIFIED_MARKER`]).
    async fn servable(
        self: &Arc<Self>,
        mirror: &Mirror,
        wants: &[String],
        history: bool,
        credential: Option<&SecretString>,
        held: OwnedRwLockReadGuard<()>,
        deadline: tokio::time::Instant,
    ) -> Result<OwnedRwLockReadGuard<()>, NotReady> {
        if !history {
            return Ok(held);
        }
        self.restore(&mirror.path).await;
        let locks = self.locks(&mirror.path);
        loop {
            // Watched before asking, so a check that ends in between wakes it.
            let mut ended = locks.checks.subscribe();
            match self.next(&mirror.path) {
                Next::Serve => return Ok(held),
                Next::Verify(generation) => {
                    tokio::spawn(Arc::clone(self).verify(mirror.clone(), generation));
                }
                Next::Decline(NotReady::Unverified) => {}
                Next::Rebuild => {
                    tokio::spawn(Arc::clone(self).rebuild(
                        mirror.clone(),
                        wants.to_vec(),
                        credential.cloned(),
                    ));
                    return Err(NotReady::Rebuilding);
                }
                Next::Decline(why) => return Err(why),
            }
            // The sender lives in `locks`, held here, so this ends only when
            // a check ends.
            let _ = self
                .within(deadline, ended.changed(), mirror, Wait::Check)
                .await?;
        }
    }

    /// Records the mirror at `path` verified, when the agent has no record
    /// of it yet (the first history fetch since a restart) and its
    /// fingerprint matches the one its last passing check wrote (#385).
    async fn restore(&self, path: &Path) {
        if lock(&self.verifications).contains_key(path) {
            return;
        }
        let Ok(written) = tokio::fs::read_to_string(path.join(VERIFIED_MARKER)).await else {
            return;
        };
        let Ok(now) = fingerprint(path).await else {
            return;
        };
        if written.trim() != now {
            tracing::info!(
                "Git cache: the mirror {} changed since its last check, so it is checked before its history is served",
                path.display()
            );
            return;
        }
        let mut verifications = lock(&self.verifications);
        if !verifications.contains_key(path) {
            verifications.insert(
                path.to_path_buf(),
                Verification {
                    generation: 0,
                    verified: Some(0),
                    ..Verification::default()
                },
            );
            tracing::info!(
                "Git cache: the mirror {} is unchanged since its last check, so its history is served",
                path.display()
            );
        }
    }

    /// Starts a check of `mirror` in the background unless it is verified,
    /// a check or a rebuild runs, or it failed its last check (a job's
    /// history fetch rebuilds it then, with the job's credential).
    fn check_soon(self: &Arc<Self>, mirror: &Mirror) {
        let generation = {
            let mut verifications = lock(&self.verifications);
            let verification = verifications.entry(mirror.path.clone()).or_default();
            if verification.broken
                || verification.rebuilding
                || verification.checking
                || verification.verified == Some(verification.generation)
            {
                return;
            }
            verification.checking = true;
            verification.generation
        };
        tokio::spawn(Arc::clone(self).verify(mirror.clone(), generation));
    }

    /// What a history fetch from the mirror at `path` does next; a check or
    /// a rebuild it starts is recorded as running here, so only one runs.
    fn next(&self, path: &Path) -> Next {
        let mut verifications = lock(&self.verifications);
        let verification = verifications.entry(path.to_path_buf()).or_default();
        if verification.rebuilding {
            return Next::Decline(NotReady::Rebuilding);
        }
        if verification.broken {
            if verification
                .rebuild_failed
                .is_some_and(|failed| failed.elapsed() < REBUILD_RETRY_AFTER)
            {
                return Next::Decline(NotReady::RebuildFailed);
            }
            verification.rebuilding = true;
            return Next::Rebuild;
        }
        if verification.verified == Some(verification.generation) {
            return Next::Serve;
        }
        if verification.checking {
            return Next::Decline(NotReady::Unverified);
        }
        verification.checking = true;
        Next::Verify(verification.generation)
    }

    /// Records that what the mirror at `path` serves history from may have
    /// changed: a fetch into it, or an upload-pack that failed on it. Its
    /// history is served again once a check of it passes.
    pub(super) fn unverify(&self, path: &Path) {
        let mut verifications = lock(&self.verifications);
        let verification = verifications.entry(path.to_path_buf()).or_default();
        verification.generation = verification.generation.wrapping_add(1);
        drop(verifications);
        unmark(path);
    }

    /// Checks `mirror` as it is at `generation`, holding its shared lock,
    /// and records the result: verified at that generation, or broken, so
    /// the next history fetch rebuilds it. The check needs no credential.
    async fn verify(self: Arc<Self>, mirror: Mirror, generation: u64) {
        let began = Instant::now();
        let held = Arc::clone(&self.locks(&mirror.path).access)
            .read_owned()
            .await;
        // Evicted meanwhile: there is nothing to check. The fingerprint is
        // taken before and after, so one written belongs to what was checked.
        let (result, before, after) = if mirror.path.join("HEAD").is_file() {
            let before = fingerprint(&mirror.path).await.ok();
            let result = check(&mirror.path, self.check_memory.as_ref()).await;
            (Some(result), before, fingerprint(&mirror.path).await.ok())
        } else {
            (None, None, None)
        };
        drop(held);
        let mark = {
            let mut verifications = lock(&self.verifications);
            let verification = verifications.entry(mirror.path.clone()).or_default();
            verification.checking = false;
            let mark = matches!(result, Some(Ok(())))
                && verification.generation == generation
                && before.is_some()
                && before == after;
            record(verification, &mirror, generation, result, began);
            mark.then_some(before).flatten()
        };
        if let Some(fingerprint) = mark {
            self.mark(&mirror.path, generation, &fingerprint).await;
        }
        self.locks(&mirror.path)
            .checks
            .send_modify(|ended| *ended = ended.wrapping_add(1));
    }

    /// Writes [`VERIFIED_MARKER`] into the mirror at `path`, which passed its
    /// check at `generation` with `fingerprint`, through a temporary file so
    /// a restart never reads half of one. Removed again when the mirror
    /// changed meanwhile.
    async fn mark(&self, path: &Path, generation: u64, fingerprint: &str) {
        let temporary = path.join(format!("{VERIFIED_MARKER}.{}", uuid::Uuid::new_v4()));
        let written = async {
            tokio::fs::write(&temporary, format!("{fingerprint}\n")).await?;
            tokio::fs::rename(&temporary, path.join(VERIFIED_MARKER)).await
        }
        .await;
        if let Err(error) = written {
            let _ = tokio::fs::remove_file(&temporary).await;
            tracing::debug!(
                "Git cache: cannot record the check of {}: {error}",
                path.display()
            );
            return;
        }
        let changed = lock(&self.verifications)
            .get(path)
            .is_none_or(|verification| verification.generation != generation);
        if changed {
            unmark(path);
        }
    }

    /// Rebuilds `mirror`, which failed its check: a new mirror beside it,
    /// filled with the whole history of `wants` with the `credential` of the
    /// job whose fetch started the rebuild (held in memory until it ends),
    /// checked, then swapped in. The old mirror serves depth-1 fetches
    /// meanwhile.
    async fn rebuild(
        self: Arc<Self>,
        mirror: Mirror,
        wants: Vec<String>,
        credential: Option<SecretString>,
    ) {
        let began = Instant::now();
        tracing::info!(
            "Git cache: rebuilding the mirror of {} with the whole history of {} wanted object(s)",
            mirror.name(),
            wants.len()
        );
        let result = self.rebuilt(&mirror, &wants, credential.as_ref()).await;
        drop(credential);
        match result {
            Ok(()) => tracing::info!(
                "Git cache: rebuilt and verified the mirror of {} in {:.1}s",
                mirror.name(),
                began.elapsed().as_secs_f64()
            ),
            Err(error) => {
                {
                    let mut verifications = lock(&self.verifications);
                    let verification = verifications.entry(mirror.path.clone()).or_default();
                    verification.rebuilding = false;
                    verification.rebuild_failed = Some(Instant::now());
                }
                tracing::warn!(
                    "Git cache: rebuilding the mirror of {} failed, so its history fetches go to GitHub until a later rebuild: {error:#}",
                    mirror.name()
                );
            }
        }
    }

    /// [`Store::rebuild`]'s work; the new mirror is removed when it fails.
    async fn rebuilt(
        &self,
        mirror: &Mirror,
        wants: &[String],
        credential: Option<&SecretString>,
    ) -> Result<()> {
        let staging = staging(&mirror.path).await?;
        let result = async {
            self.fetch(&staging, mirror, wants, None, credential, &mut 0)
                .await?;
            check(&staging, self.check_memory.as_ref())
                .await
                .map_err(|failure| {
                    anyhow::anyhow!("the new mirror failed its check too ({failure})")
                })?;
            self.swap(&mirror.path, &staging, wants).await
        }
        .await;
        if result.is_err() {
            let _ = tokio::fs::remove_dir_all(&staging).await;
        }
        result
    }

    /// Puts the checked new mirror `staging`, which holds `wants`, in place
    /// of the mirror at `path` in one hold of its exclusive lock, and
    /// records it verified; then removes the old one.
    async fn swap(&self, path: &Path, staging: &Path, wants: &[String]) -> Result<()> {
        let parent = path.parent().context("a mirror has a parent")?;
        let replaced = parent.join(format!("{REPLACED}{}", uuid::Uuid::new_v4()));
        let exclusive = self
            .exclusive(path, SWAP_TIMEOUT)
            .await
            .with_context(|| format!("the mirror stayed in use for {SWAP_TIMEOUT:?}"))?;
        let moved = match tokio::fs::rename(path, &replaced).await {
            Ok(()) => true,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
            Err(error) => return Err(error).context("cannot move the old mirror aside"),
        };
        if let Err(error) = tokio::fs::rename(staging, path).await {
            if moved {
                let _ = tokio::fs::rename(&replaced, path).await;
            }
            return Err(error).context("cannot put the new mirror in place");
        }
        self.forget(path, None);
        lock(&self.verifications).insert(
            path.to_path_buf(),
            Verification {
                generation: 1,
                verified: Some(1),
                ..Verification::default()
            },
        );
        let now = Instant::now();
        lock(&self.served)
            .entry(path.to_path_buf())
            .or_default()
            .extend(wants.iter().map(|sha| (sha.clone(), now)));
        lock(&self.refreshed).insert(path.to_path_buf());
        touch(path);
        if let Ok(fingerprint) = fingerprint(path).await {
            self.mark(path, 1, &fingerprint).await;
        }
        drop(exclusive);
        if moved {
            if let Err(error) = tokio::fs::remove_dir_all(&replaced).await {
                tracing::debug!(
                    "Git cache: cannot remove the replaced mirror {}: {error}",
                    replaced.display()
                );
            }
        }
        Ok(())
    }

    /// Which of `wants` the mirror at `path` lacks.
    async fn missing(&self, path: &Path, wants: &[String]) -> Result<Vec<String>, NotReady> {
        Ok(self.lookup(path, wants).await?.missing)
    }

    /// Which of `wants` the mirror at `path` lacks, and whether a commit or
    /// a tag is among those it has. A fetch asks for thousands of blobs at
    /// once when a partial clone checks out (#385): `git` reads them all
    /// from its stdin while it writes its answer. A failure to read them is
    /// a warning, since the fetch then goes to GitHub.
    async fn lookup(&self, path: &Path, wants: &[String]) -> Result<Found, NotReady> {
        if !path.join("HEAD").is_file() {
            return Ok(Found {
                missing: wants.to_vec(),
                commits: false,
            });
        }
        let input = wants.iter().fold(String::new(), |mut lines, want| {
            lines.push_str(want);
            lines.push('\n');
            lines
        });
        let output = git(
            &[
                "--git-dir".as_ref(),
                path.as_os_str(),
                "cat-file".as_ref(),
                "--batch-check".as_ref(),
            ],
            &[],
            Some(input.into_bytes()),
            GIT_TIMEOUT,
        )
        .await
        .map_err(|error| {
            tracing::warn!(
                "Git cache: cannot read which of {} wanted object(s) the mirror {} holds: {error:#}",
                wants.len(),
                path.display()
            );
            NotReady::Unreadable
        })?;
        let mut found = Found {
            missing: Vec::new(),
            commits: false,
        };
        // `<oid> missing`, or `<oid> <type> <size>`.
        for line in output.lines() {
            let mut words = line.split(' ');
            match (words.next(), words.next()) {
                (Some(oid), Some("missing")) => found.missing.push(oid.to_owned()),
                (Some(_), Some("commit" | "tag")) => found.commits = true,
                _ => {}
            }
        }
        Ok(found)
    }

    /// Fetches `objects` into the mirror, each to its own want ref, creating
    /// the mirror first if need be: at depth 1 while it is shallow (or empty)
    /// and no `history` is needed; `--unshallow`, once, when `history` is
    /// needed of a shallow mirror, with its shallow commits; incrementally,
    /// with no depth, once it is whole. The mirror's history is unverified
    /// after it. One that fails is counted ([`Locks::failed`]) before the
    /// caller lets go of the `refresh` mutex.
    async fn refresh(
        &self,
        mirror: &Mirror,
        objects: &[String],
        history: bool,
        credential: Option<&SecretString>,
        by: By,
    ) -> Result<()> {
        let result = self
            .refreshing(mirror, objects, history, credential, by)
            .await;
        if result.is_err() {
            self.locks(&mirror.path)
                .failed
                .fetch_add(1, Ordering::AcqRel);
        }
        result
    }

    /// [`Store::refresh`]'s work.
    async fn refreshing(
        &self,
        mirror: &Mirror,
        objects: &[String],
        history: bool,
        credential: Option<&SecretString>,
        by: By,
    ) -> Result<()> {
        let began = Instant::now();
        if !mirror.path.join("HEAD").is_file() {
            self.create(&mirror.path).await?;
        }
        let state = self.state(&mirror.path).await?;
        let (depth, how) = match (state, history) {
            (State::Shallow, true) => (Some("--unshallow"), "with its whole history (unshallow)"),
            (State::Empty | State::Shallow, false) => (Some("--depth=1"), "at depth 1"),
            (State::Empty, true) => (None, "with its whole history"),
            (State::Whole, _) => (None, "incrementally"),
        };
        // Making a shallow mirror whole fetches every commit its `shallow`
        // file lists as well, each under its own want ref, so every earlier
        // depth-1 tip gets its whole history (#315).
        let mut fetched = objects.to_vec();
        if state == State::Shallow && history {
            for commit in shallow_commits(&mirror.path).await {
                if !fetched.contains(&commit) {
                    fetched.push(commit);
                }
            }
        }
        let mut connections = 0;
        let mut result = self
            .fetch(
                &mirror.path,
                mirror,
                &fetched,
                depth,
                credential,
                &mut connections,
            )
            .await;
        if let Err(error) = &result
            && fetched.len() > objects.len()
        {
            // An earlier tip may be gone from GitHub (a pull request's merge
            // commit it recomputed, say). The unshallow deepens every
            // shallow commit it sends all the same.
            tracing::debug!(
                "Git cache: making {} whole with its shallow commits failed, trying with the objects asked for only: {error:#}",
                mirror.name()
            );
            objects.clone_into(&mut fetched);
            result = self
                .fetch(
                    &mirror.path,
                    mirror,
                    &fetched,
                    depth,
                    credential,
                    &mut connections,
                )
                .await;
        }
        result.with_context(|| tried(connections))?;
        // What a job asked for, or a warm-up fetched, counts as served now,
        // so tidy keeps it; the shallow commits fetched again with it keep
        // their own clocks. Only a job's refresh counts as a use of the
        // mirror (#323).
        let now = Instant::now();
        lock(&self.served)
            .entry(mirror.path.clone())
            .or_default()
            .extend(objects.iter().map(|sha| (sha.clone(), now)));
        lock(&self.refreshed).insert(mirror.path.clone());
        self.unverify(&mirror.path);
        if by == By::Job {
            touch(&mirror.path);
        }
        let whose = match by {
            By::Job => "",
            By::Warm => " for a warm-up",
        };
        tracing::info!(
            "Git cache: fetched {} wanted object(s) of {} into its mirror {how}{whose} in {:.1}s ({})",
            fetched.len(),
            mirror.name(),
            began.elapsed().as_secs_f64(),
            tried(connections)
        );
        Ok(())
    }

    /// Fetches `objects` of `mirror`'s repository from GitHub into the
    /// repository at `git_dir` (the mirror, or a rebuild's new one), each to
    /// its own want ref, with `depth` (`--depth=1`, `--unshallow`, or none
    /// for whole history). The job's header, or the warm-up's App token
    /// (#327), reaches `git` only through its environment.
    ///
    /// The refspecs go to `git fetch --stdin`, never its arguments: a
    /// partial clone's checkout asks for thousands of blobs (#385), which
    /// are fetched by id as commits are. A `git fetch` that fails is tried
    /// again after each of the retry waits ([`RETRY_WAITS`]), each attempt
    /// under the stall limit, all of them within [`REFRESH_TIMEOUT`]: no
    /// attempt starts with less than the stall limit left.
    ///
    /// Each connection made to GitHub for it is counted in `connections`
    /// (#401).
    async fn fetch(
        &self,
        git_dir: &Path,
        mirror: &Mirror,
        objects: &[String],
        depth: Option<&str>,
        credential: Option<&SecretString>,
        connections: &mut usize,
    ) -> Result<()> {
        let url = format!("{}/{}/{}.git", self.upstream, mirror.owner, mirror.repo);
        let refspecs = objects.iter().fold(String::new(), |mut lines, sha| {
            lines.extend(["+", sha.as_str(), ":", WANT_REFS, sha.as_str(), "\n"]);
            lines
        });
        let mut args: Vec<&OsStr> = vec![
            "--git-dir".as_ref(),
            git_dir.as_os_str(),
            "fetch".as_ref(),
            "--quiet".as_ref(),
        ];
        args.extend(depth.map(OsStr::new));
        args.extend([
            OsStr::new("--no-tags"),
            OsStr::new("--stdin"),
            OsStr::new(&url),
        ]);
        let mut config: Vec<(&str, String)> = Vec::new();
        if let Some(credential) = credential {
            config.push((
                "http.extraheader",
                format!("Authorization: {}", credential.expose_secret()),
            ));
        }
        if let Some(ca) = &self.upstream_ca {
            config.push(("http.sslCAInfo", ca.display().to_string()));
        }
        // A transfer that stalls is given up, and the fetch waiting on it
        // passed through, instead of holding the job until the connection
        // drops.
        config.extend(stall_config(self.stall_limit));
        let began = Instant::now();
        let attempts = self.retry_waits.len() + 1;
        let mut attempt = 1;
        loop {
            let left = REFRESH_TIMEOUT.saturating_sub(began.elapsed());
            let Err(error) = self
                .fetch_connected(mirror, &args, &config, &refspecs, left, connections)
                .await
            else {
                return Ok(());
            };
            let Some(wait) = retry_wait(
                &self.retry_waits,
                attempt,
                began.elapsed(),
                self.stall_limit,
                REFRESH_TIMEOUT,
            ) else {
                return Err(error);
            };
            tracing::info!(
                "Git cache: fetching {} object(s) of {} into its mirror failed (attempt {attempt} of {attempts}); trying again in {wait:?}: {error:#}",
                objects.len(),
                mirror.name()
            );
            tokio::time::sleep(wait).await;
            attempt += 1;
        }
    }

    /// One attempt at the `git fetch` of `mirror`'s repository that `args`
    /// and `config` make, its `refspecs` its input, within `timeout`. While
    /// its connection to GitHub is not set up within the connect bound, it is
    /// started again at once, on a new one (#401), for up to
    /// [`CONNECT_PATIENCE`]; once one is set up, only the stall limit and
    /// `timeout` end it.
    async fn fetch_connected(
        &self,
        mirror: &Mirror,
        args: &[&OsStr],
        config: &[(&str, String)],
        refspecs: &str,
        timeout: Duration,
        connections: &mut usize,
    ) -> Result<()> {
        let began = Instant::now();
        loop {
            *connections += 1;
            let left = timeout.saturating_sub(began.elapsed());
            let input = refspecs.as_bytes().to_vec();
            let Err(Hung) = git_fetch(args, config, input, self.connect_bound, left).await? else {
                return Ok(());
            };
            anyhow::ensure!(
                began.elapsed() + self.connect_bound <= CONNECT_PATIENCE,
                "no connection to GitHub was set up within {:?}, each given {:?}",
                began.elapsed(),
                self.connect_bound
            );
            tracing::info!(
                "Git cache: a connection to GitHub for a fetch of {} was not set up within {:?}; trying a new one",
                mirror.name(),
                self.connect_bound
            );
        }
    }

    /// What the mirror at `path` holds: shallow while git keeps a `shallow`
    /// file in it, otherwise empty or whole by whether it has a ref.
    async fn state(&self, path: &Path) -> Result<State> {
        if shallow(path) {
            return Ok(State::Shallow);
        }
        let refs = git(
            &[
                "--git-dir".as_ref(),
                path.as_os_str(),
                "for-each-ref".as_ref(),
                "--count=1".as_ref(),
                "--format=%(refname)".as_ref(),
            ],
            &[],
            None,
            GIT_TIMEOUT,
        )
        .await?;
        Ok(if refs.trim().is_empty() {
            State::Empty
        } else {
            State::Whole
        })
    }

    /// A new, empty mirror at `path`, put in place whole.
    async fn create(&self, path: &Path) -> Result<()> {
        let staging = staging(path).await?;
        if let Err(error) = tokio::fs::rename(&staging, path).await {
            let _ = tokio::fs::remove_dir_all(&staging).await;
            return Err(error).context(format!("cannot create the mirror {}", path.display()));
        }
        Ok(())
    }

    /// Records that the mirror at `path` served `wants` to a job.
    pub(super) fn used(&self, path: &Path, wants: &[String]) {
        let now = Instant::now();
        lock(&self.served)
            .entry(path.to_path_buf())
            .or_default()
            .extend(wants.iter().map(|sha| (sha.clone(), now)));
        if let Some(used) = lock(&self.jobs).get_mut(path) {
            used.at = now;
        }
        touch(path);
    }

    /// When the want ref for `sha` in the mirror at `path` was last served.
    pub(super) fn last_served(&self, path: &Path, sha: &str) -> Instant {
        lock(&self.served)
            .get(path)
            .and_then(|served| served.get(sha).copied())
            .unwrap_or(self.started)
    }

    /// Forgets the want refs of `path` that were dropped, or all of them and
    /// whether its history is verified.
    pub(super) fn forget(&self, path: &Path, dropped: Option<&[String]>) {
        let mut served = lock(&self.served);
        if let Some(dropped) = dropped {
            if let Some(served) = served.get_mut(path) {
                for sha in dropped {
                    served.remove(sha);
                }
            }
        } else {
            served.remove(path);
            lock(&self.verifications).remove(path);
            lock(&self.jobs).remove(path);
            lock(&self.tallies).remove(path);
        }
    }

    /// Whether the mirror at `path` was refreshed since this was last asked.
    pub(super) fn take_refreshed(&self, path: &Path) -> bool {
        lock(&self.refreshed).remove(path)
    }
}

/// The wait before the attempt after the `failed`th to fetch from GitHub,
/// `elapsed` after the first began, given the retry `waits`: `None` when
/// the waits are used up, or when the next attempt would start with less
/// than `least` (the stall limit) of the `budget` left.
pub(super) fn retry_wait(
    waits: &[Duration],
    failed: usize,
    elapsed: Duration,
    least: Duration,
    budget: Duration,
) -> Option<Duration> {
    let wait = *waits.get(failed.checked_sub(1)?)?;
    (elapsed.saturating_add(wait).saturating_add(least) <= budget).then_some(wait)
}

/// How many `connections` to GitHub a refresh tried, for the log (#401).
fn tried(connections: usize) -> String {
    let s = if connections == 1 { "" } else { "s" };
    format!("{connections} connection attempt{s}")
}

/// Whether the mirror at `path` is shallow: git keeps the commits whose
/// parents it lacks in its `shallow` file, and removes the file when there
/// are none.
fn shallow(path: &Path) -> bool {
    path.join("shallow").is_file()
}

/// Records the `result` of a check of `mirror` that ran at `generation`.
fn record(
    verification: &mut Verification,
    mirror: &Mirror,
    generation: u64,
    result: Option<Result<(), Failure>>,
    began: Instant,
) {
    match result {
        None => {}
        Some(Ok(())) => {
            verification.verified = Some(generation);
            tracing::info!(
                "Git cache: verified the history in the mirror of {} in {:.1}s",
                mirror.name(),
                began.elapsed().as_secs_f64()
            );
        }
        Some(Err(failure)) => {
            verification.broken = true;
            tracing::warn!(
                "Git cache: verifying {} failed ({failure}); passing its history fetches to GitHub and rebuilding its mirror",
                mirror.name()
            );
        }
    }
}

/// Removes [`VERIFIED_MARKER`] from the mirror at `path`: what it serves
/// history from may have changed.
fn unmark(path: &Path) {
    match std::fs::remove_file(path.join(VERIFIED_MARKER)) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => tracing::debug!(
            "Git cache: cannot remove the check record of {}: {error}",
            path.display()
        ),
    }
}

/// What serving history from the mirror at `path` relies on, as a SHA-256
/// in hex (#385): every ref and the object it names; every file in
/// `objects/pack` by name (git names a pack and its index by their content,
/// so a new, replaced or repacked pack changes the list); every loose object
/// by name (its id); and its `shallow` file. Any write to its refs, its
/// objects or its history changes it, whoever made it.
async fn fingerprint(path: &Path) -> Result<String> {
    use sha2::{Digest as _, Sha256};
    let refs = git(
        &[
            "--git-dir".as_ref(),
            path.as_os_str(),
            "for-each-ref".as_ref(),
            "--format=%(objectname) %(refname)".as_ref(),
        ],
        &[],
        None,
        GIT_TIMEOUT,
    )
    .await?;
    let objects = path.join("objects");
    let mut packs = names(&objects.join("pack"))
        .await
        .context("cannot list the mirror's packs")?;
    // A pack being written is not yet one the mirror serves.
    packs.retain(|name| !name.starts_with("tmp_"));
    packs.sort();
    let mut loose = Vec::new();
    for fanout in names(&objects)
        .await
        .context("cannot list the mirror's objects")?
    {
        if fanout.len() == 2 && fanout.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            for object in names(&objects.join(&fanout)).await? {
                if !object.starts_with("tmp_") {
                    loose.push(format!("{fanout}{object}"));
                }
            }
        }
    }
    loose.sort();
    let shallow = match tokio::fs::read(path.join("shallow")).await {
        Ok(listed) => Some(listed),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error).context("cannot read the mirror's shallow file"),
    };
    let mut hasher = Sha256::new();
    hasher.update(b"refs\n");
    hasher.update(refs.as_bytes());
    hasher.update(b"\npacks\n");
    for pack in &packs {
        hasher.update(pack.as_bytes());
        hasher.update(b"\n");
    }
    hasher.update(b"loose\n");
    for object in &loose {
        hasher.update(object.as_bytes());
        hasher.update(b"\n");
    }
    match &shallow {
        Some(listed) => {
            hasher.update(b"shallow\n");
            hasher.update(listed);
        }
        None => hasher.update(b"whole\n"),
    }
    Ok(crate::tree::hex(&hasher.finalize()))
}

/// The names of the entries of the folder at `path`.
async fn names(path: &Path) -> Result<Vec<String>> {
    let mut names = Vec::new();
    let mut entries = tokio::fs::read_dir(path).await?;
    while let Some(entry) = entries.next_entry().await? {
        names.push(entry.file_name().to_string_lossy().into_owned());
    }
    Ok(names)
}

/// The commits the `shallow` file of the mirror at `path` lists.
async fn shallow_commits(path: &Path) -> Vec<String> {
    tokio::fs::read_to_string(path.join("shallow"))
        .await
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && line.chars().all(|c| c.is_ascii_hexdigit()))
        .map(str::to_owned)
        .collect()
}

/// Marks the mirror at `path` as used now.
fn touch(path: &Path) {
    let marker = path.join(USED_MARKER);
    let touched = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&marker)
        .and_then(|file| file.set_modified(SystemTime::now()));
    if let Err(error) = touched {
        tracing::debug!("Git cache: cannot mark {} used: {error}", path.display());
    }
}

/// A new, empty mirror to go at `path`, configured ([`configure`]), in a
/// directory beside it that nothing takes for a mirror.
async fn staging(path: &Path) -> Result<PathBuf> {
    let parent = path.parent().context("a mirror has a parent")?;
    tokio::fs::create_dir_all(parent).await?;
    let staging = parent.join(format!("{CREATING}{}", uuid::Uuid::new_v4()));
    let made = async {
        git(
            &[
                "init".as_ref(),
                "--quiet".as_ref(),
                "--bare".as_ref(),
                staging.as_os_str(),
            ],
            &[],
            None,
            GIT_TIMEOUT,
        )
        .await?;
        configure(&staging).await
    }
    .await;
    if let Err(error) = made {
        let _ = tokio::fs::remove_dir_all(&staging).await;
        return Err(error);
    }
    Ok(staging)
}

/// Sets [`MIRROR_CONFIG`] in the mirror at `path`, and deletes every
/// reachability bitmap in it. Idempotent.
pub(super) async fn configure(path: &Path) -> Result<()> {
    for (key, value) in MIRROR_CONFIG {
        git(
            &[
                "--git-dir".as_ref(),
                path.as_os_str(),
                "config".as_ref(),
                "--replace-all".as_ref(),
                key.as_ref(),
                value.as_ref(),
            ],
            &[],
            None,
            GIT_TIMEOUT,
        )
        .await?;
    }
    let bitmaps = bitmaps(path).await?;
    for bitmap in &bitmaps {
        tokio::fs::remove_file(bitmap)
            .await
            .with_context(|| format!("cannot delete {}", bitmap.display()))?;
    }
    if !bitmaps.is_empty() {
        tracing::info!(
            "Git cache: deleted {} reachability bitmap(s) from the mirror {}",
            bitmaps.len(),
            path.display()
        );
    }
    Ok(())
}

/// The reachability bitmaps in the repository at `path`: a pack's or a
/// multi-pack-index's `*.bitmap`.
async fn bitmaps(path: &Path) -> Result<Vec<PathBuf>> {
    let mut bitmaps = Vec::new();
    let mut entries = match tokio::fs::read_dir(path.join("objects").join("pack")).await {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(bitmaps),
        Err(error) => return Err(error.into()),
    };
    while let Some(entry) = entries.next_entry().await? {
        let file = entry.path();
        if file
            .extension()
            .is_some_and(|extension| extension == "bitmap")
        {
            bitmaps.push(file);
        }
    }
    Ok(bitmaps)
}

/// Proves what a client would get of the mirror at `path` (#315): the pack
/// of every want ref's whole history, made as upload-pack makes it (its
/// `pack-objects`, with [`UPLOAD_PACK_CONFIG`]), read into a scratch
/// repository and found connected there by `git fsck`. A mirror that holds a
/// reachability bitmap fails whatever its pack: no mirror may hold one, so
/// one there was written outside the cache's control.
///
/// The scratch repository is in `memory` when that is given and has room
/// (#406), otherwise beside the mirror. In memory the check counts when it
/// passes, or when git names an object the pack lacks. Any other failure may
/// come of the memory running out, so the check runs again on disk, once the
/// memory is freed, and that result counts.
async fn check(path: &Path, memory: Option<&Arc<CheckMemory>>) -> Result<(), Failure> {
    if let Some(bitmap) = bitmaps(path).await?.first() {
        let file = bitmap
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        return Err(Failure::Bitmap(file));
    }
    let wants = git(
        &[
            "--git-dir".as_ref(),
            path.as_os_str(),
            "for-each-ref".as_ref(),
            "--format=%(objectname)".as_ref(),
            WANT_REFS.as_ref(),
        ],
        &[],
        None,
        GIT_TIMEOUT,
    )
    .await?;
    let wants: Vec<&str> = wants.lines().collect();
    if wants.is_empty() {
        return Ok(());
    }
    if let Some(memory) = memory {
        match memory.copy(path).await {
            Ok(copy) => {
                let result = check_pack(path, copy.path(), &wants, Some(copy.room())).await;
                // Off the runtime's threads: it may be a GB of files.
                let _ = tokio::task::spawn_blocking(move || drop(copy)).await;
                match result {
                    Ok(())
                    | Err(Failure::Incomplete {
                        missing: Some(_), ..
                    }) => return result,
                    Err(failure) => tracing::info!(
                        "Git cache: checking the mirror {} in memory did not finish, so it is checked on disk: {failure}",
                        path.display()
                    ),
                }
            }
            Err(why) => tracing::info!(
                "Git cache: checking the mirror {} on disk, not in memory: {why:#}",
                path.display()
            ),
        }
    }
    let parent = path.parent().context("a mirror has a parent")?;
    let scratch = parent.join(format!("{VERIFYING}{}", uuid::Uuid::new_v4()));
    let result = check_pack(path, &scratch, &wants, None).await;
    let _ = tokio::fs::remove_dir_all(&scratch).await;
    result
}

/// [`check`]'s pack of `wants` from the mirror at `path`, read into a new
/// repository at `scratch` and checked there. In memory, `room` is what the
/// pack and its indexes may take ([`memory::pass`]).
async fn check_pack(
    path: &Path,
    scratch: &Path,
    wants: &[&str],
    room: Option<u64>,
) -> Result<(), Failure> {
    let mut init: Vec<&OsStr> = vec!["init".as_ref(), "--quiet".as_ref(), "--bare".as_ref()];
    if room.is_some() {
        // No sample hooks, which would take memory nobody counted.
        init.push("--template=".as_ref());
    }
    init.push(scratch.as_os_str());
    git(&init, &[], None, GIT_TIMEOUT).await?;
    let config = UPLOAD_PACK_CONFIG.map(|(key, value)| (key, value.to_owned()));
    let mut packing = command(&config);
    packing
        .args([
            "--git-dir".as_ref(),
            path.as_os_str(),
            "pack-objects".as_ref(),
            "--revs".as_ref(),
            "--stdout".as_ref(),
            "--delta-base-offset".as_ref(),
            "-q".as_ref(),
        ])
        // What git says is matched in English.
        .env("LC_ALL", "C")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut indexing = command(&[]);
    indexing
        .args([
            "--git-dir".as_ref(),
            scratch.as_os_str(),
            "index-pack".as_ref(),
            "--stdin".as_ref(),
        ])
        .env("LC_ALL", "C")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut packer = packing.spawn().context("couldn't run `git pack-objects`")?;
    let mut indexer = indexing.spawn().context("couldn't run `git index-pack`")?;
    let (
        Some(mut revisions),
        Some(mut pack),
        Some(pack_said),
        Some(mut index_input),
        Some(index_said),
    ) = (
        packer.stdin.take(),
        packer.stdout.take(),
        packer.stderr.take(),
        indexer.stdin.take(),
        indexer.stderr.take(),
    )
    else {
        return Err(anyhow::anyhow!("git's pipes were not set up").into());
    };
    let input = wants.iter().fold(String::new(), |mut lines, want| {
        lines.push_str(want);
        lines.push('\n');
        lines
    });
    let run = async {
        let feeding = async move {
            // pack-objects reads every revision before it writes; one that
            // stops reading early has failed, and says why.
            let _ = revisions.write_all(input.as_bytes()).await;
        };
        let piping = async move {
            let copied = match room {
                None => tokio::io::copy(&mut pack, &mut index_input)
                    .await
                    .map(|_| true),
                Some(room) => memory::pass(&mut pack, &mut index_input, room).await,
            };
            drop(index_input);
            copied
        };
        let ((), copied, pack_said, index_said) =
            tokio::join!(feeding, piping, complaint(pack_said), complaint(index_said));
        let packed = packer.wait().await?;
        let indexed = indexer.wait().await?;
        Ok::<_, std::io::Error>((copied, packed, indexed, pack_said, index_said))
    };
    let (copied, packed, indexed, pack_said, index_said) = tokio::time::timeout(CHECK_TIMEOUT, run)
        .await
        .map_err(|_| anyhow::anyhow!("making the pack took over {CHECK_TIMEOUT:?}"))??;
    if matches!(copied, Ok(false)) {
        return Err(Failure::NoRoom);
    }
    let missing = first_missing(&pack_said);
    if !packed.success() && missing.is_some() {
        return Err(Failure::Incomplete {
            missing,
            said: pack_said,
        });
    }
    if !indexed.success() {
        return Err(anyhow::anyhow!("`git index-pack` failed: {index_said}").into());
    }
    if !packed.success() {
        return Err(Failure::Incomplete {
            missing,
            said: pack_said,
        });
    }
    copied.context("cannot pass the pack to `git index-pack`")?;

    let mut fsck = command(&[]);
    fsck.args([
        "--git-dir".as_ref(),
        scratch.as_os_str(),
        "fsck".as_ref(),
        "--connectivity-only".as_ref(),
        "--no-dangling".as_ref(),
        "--no-progress".as_ref(),
    ])
    .args(wants)
    .env("LC_ALL", "C")
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    let output = tokio::time::timeout(CHECK_TIMEOUT, fsck.output())
        .await
        .map_err(|_| anyhow::anyhow!("`git fsck` took over {CHECK_TIMEOUT:?}"))??;
    if output.status.success() {
        return Ok(());
    }
    let said = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    Err(Failure::Incomplete {
        missing: first_missing(&said),
        said: said
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .take(SAID_LINES)
            .collect::<Vec<_>>()
            .join("; "),
    })
}

/// The first 4 KiB of what a git command says on `stream`, which is read to
/// its end so the command never blocks on it.
async fn complaint(mut stream: impl AsyncRead + Unpin) -> String {
    let mut said = Vec::new();
    let _ = (&mut stream).take(4096).read_to_end(&mut said).await;
    let _ = tokio::io::copy(&mut stream, &mut tokio::io::sink()).await;
    String::from_utf8_lossy(&said).trim().to_owned()
}

/// The first object git's output `said` names as missing ([`SAYS_MISSING`]).
fn first_missing(said: &str) -> Option<String> {
    said.lines().find_map(|line| {
        SAYS_MISSING.iter().find_map(|says| {
            let (_, after) = line.split_once(says)?;
            after
                .split(|c: char| !c.is_ascii_hexdigit())
                .find(|word| word.len() == 40 || word.len() == 64)
                .map(str::to_owned)
        })
    })
}

/// `git upload-pack --stateless-rpc` on the mirror at `path`, speaking
/// protocol v2, its request to be written to its stdin, with
/// [`UPLOAD_PACK_CONFIG`].
pub(super) fn upload_pack(path: &Path) -> Command {
    let config = UPLOAD_PACK_CONFIG.map(|(key, value)| (key, value.to_owned()));
    let mut command = command(&config);
    command
        .args([
            "upload-pack".as_ref(),
            "--stateless-rpc".as_ref(),
            path.as_os_str(),
        ])
        .env("GIT_PROTOCOL", "version=2")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

/// `git` from PATH, shielded from the agent user's and the system's git
/// configuration and from any `GIT_*` variable the agent was started with
/// (a `GIT_TRACE_CURL` would print headers), with `config` set through its
/// environment only, never its arguments.
fn command(config: &[(&str, String)]) -> Command {
    let mut command = Command::new("git");
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("GIT_") {
            command.env_remove(name);
        }
    }
    command
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_CONFIG_COUNT", config.len().to_string());
    for (index, (key, value)) in config.iter().enumerate() {
        command
            .env(format!("GIT_CONFIG_KEY_{index}"), key)
            .env(format!("GIT_CONFIG_VALUE_{index}"), value);
    }
    command.stdin(Stdio::null()).kill_on_drop(true);
    command
}

/// The `git` config that gives up a refresh's transfer once it has run below
/// [`STALL_BYTES_PER_SECOND`] for `limit` (at least a second). It is passed
/// to that one `git fetch` through its environment, never written to a
/// mirror's config.
fn stall_config(limit: Duration) -> [(&'static str, String); 2] {
    [
        ("http.lowSpeedLimit", STALL_BYTES_PER_SECOND.to_string()),
        ("http.lowSpeedTime", limit.as_secs().max(1).to_string()),
    ]
}

/// Why no `git` started.
const CANNOT_RUN_GIT: &str = "couldn't run `git`; is it installed and on the agent user's PATH?";

/// Runs `git args`, as `docker()` runs `docker`: bounded by `timeout`, killed
/// if dropped, its stdout on success. The runner cache's archive builder
/// (#299) uses it too.
pub(crate) async fn git(
    args: &[&OsStr],
    config: &[(&str, String)],
    input: Option<Vec<u8>>,
    timeout: Duration,
) -> Result<String> {
    let mut command = command(config);
    command
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if input.is_some() {
        command.stdin(Stdio::piped());
    }
    let run = async {
        let mut child = command.spawn().context(CANNOT_RUN_GIT)?;
        // The input is written while the output is read (#385): `git`
        // answers as it reads (`cat-file --batch-check`), so once its answer
        // fills the pipe it stops reading, and a writer that waits for all
        // of its input to be taken first waits for ever. Closing stdin once
        // it is written ends the input.
        let feeding = feed(child.stdin.take(), input);
        let (written, output) = tokio::join!(feeding, child.wait_with_output());
        Ok::<_, anyhow::Error>((written, output?))
    };
    let (written, output) = tokio::time::timeout(timeout, run)
        .await
        .context(format!("`git` took over {timeout:?}"))??;
    let what = args
        .iter()
        .map(|arg| arg.to_string_lossy())
        .find(|arg| !arg.starts_with('-') && !arg.starts_with('/'))
        .unwrap_or_default();
    // A `git` that failed, and so stopped reading its input, says why; that
    // matters more than the broken pipe its input then met.
    anyhow::ensure!(
        output.status.success(),
        "`git {what}` failed: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    written.with_context(|| format!("cannot write the input of `git {what}`"))?;
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Runs the `git fetch` of `args`, its refspecs its `input`, bounded by
/// `timeout`, as [`git`] runs a command; [`Hung`] when a connection it makes
/// is not set up within `connect_bound` (#401). Given up for either, it is
/// killed with the helpers it started, which would otherwise hold on to the
/// connection.
async fn git_fetch(
    args: &[&OsStr],
    config: &[(&str, String)],
    input: Vec<u8>,
    connect_bound: Duration,
    timeout: Duration,
) -> Result<Result<(), Hung>> {
    let mut command = command(config);
    command
        .args(args)
        .envs(connect::TRACE)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    // Its own process group, so its helpers can be killed with it.
    #[cfg(unix)]
    command.process_group(0);
    let mut child = command.spawn().context(CANNOT_RUN_GIT)?;
    let stderr = child.stderr.take().context("git's pipes were not set up")?;
    let feeding = feed(child.stdin.take(), Some(input));
    let following = connect::SetUp::new(connect_bound).follow(stderr);
    let run = async {
        // git reads all of its input before it connects, so a connection that
        // hangs finds the input written.
        let (written, said) = tokio::join!(feeding, following);
        let Ok(said) = said else {
            return Ok(Err(Hung));
        };
        Ok::<_, std::io::Error>(Ok((written, said, child.wait().await?)))
    };
    let ended = tokio::time::timeout(timeout, run).await;
    let (written, said, status) = match ended {
        Ok(Ok(Ok(ended))) => ended,
        Ok(Ok(Err(Hung))) => {
            kill_group(&mut child).await;
            return Ok(Err(Hung));
        }
        Ok(Err(error)) => return Err(error.into()),
        Err(_) => {
            kill_group(&mut child).await;
            anyhow::bail!("`git` took over {timeout:?}");
        }
    };
    anyhow::ensure!(status.success(), "`git fetch` failed: {}", said.trim());
    written.context("cannot write the input of `git fetch`")?;
    Ok(Ok(()))
}

/// Kills `child`, started in a process group of its own, and every process in
/// that group, and reaps it.
async fn kill_group(child: &mut Child) {
    // Not reaped yet, so the id is still its own.
    #[cfg(unix)]
    if let Some(id) = child.id() {
        let _ = Command::new("kill")
            .args(["-KILL", "--", &format!("-{id}")])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;
    }
    let _ = child.kill().await;
}

/// Writes `input` to a command's `stdin`, which ends with it.
async fn feed(stdin: Option<ChildStdin>, input: Option<Vec<u8>>) -> std::io::Result<()> {
    match (stdin, input) {
        (Some(mut stdin), Some(input)) => stdin.write_all(&input).await,
        _ => Ok(()),
    }
}

#[cfg(test)]
mod stall_tests {
    use std::time::Duration;

    use super::stall_config;

    /// The refresh's `git fetch` gives a transfer up below 1 KB/s for the
    /// default 60 s: a slow first fetch over the lossy host's ~1 MB/s uplink is far above
    /// the rate, a dead one is far below it.
    #[test]
    fn the_default_stall_limit_is_under_1_kb_per_second_for_60_seconds() {
        assert_eq!(
            stall_config(crate::git_cache::DEFAULT_STALL_LIMIT),
            [
                ("http.lowSpeedLimit", "1000".to_owned()),
                ("http.lowSpeedTime", "60".to_owned()),
            ]
        );
    }

    /// `git` takes whole seconds, and 0 would turn the guard off.
    #[test]
    fn a_stall_limit_under_a_second_is_one_second() {
        assert_eq!(
            stall_config(Duration::from_millis(300))[1],
            ("http.lowSpeedTime", "1".to_owned())
        );
    }
}

#[cfg(test)]
mod input_tests {
    use std::{
        ffi::OsStr,
        fmt::Write as _,
        path::Path,
        time::{Duration, Instant},
    };

    use anyhow::{Context as _, Result, ensure};

    use super::{Found, Store, git, retry_wait};

    /// As many wants as a partial clone's checkout of a large repository
    /// sends at once (#385): far more than a pipe holds, both ways.
    const WANTS: usize = 5000;
    /// Well under `GIT_TIMEOUT`, so a `git` that blocks fails the test.
    const BOUND: Duration = Duration::from_secs(30);

    /// `git --git-dir <dir> args`, with an identity for commits.
    async fn in_repository(dir: &Path, args: &[&str], input: Option<&[u8]>) -> Result<String> {
        let mut all: Vec<&OsStr> = vec!["--git-dir".as_ref(), dir.as_os_str()];
        all.extend(args.iter().map(OsStr::new));
        let identity = [
            ("user.name", "Test".to_owned()),
            ("user.email", "test@example.com".to_owned()),
        ];
        Ok(git(&all, &identity, input.map(<[u8]>::to_vec), BOUND)
            .await?
            .trim()
            .to_owned())
    }

    /// A new bare repository holding a blob and a commit of an empty tree;
    /// answers the blob and the commit.
    async fn repository(dir: &Path) -> Result<(String, String)> {
        git(
            &[
                "init".as_ref(),
                "--quiet".as_ref(),
                "--bare".as_ref(),
                dir.as_os_str(),
            ],
            &[],
            None,
            BOUND,
        )
        .await?;
        let blob = in_repository(dir, &["hash-object", "-w", "--stdin"], Some(b"a blob\n")).await?;
        let tree = in_repository(dir, &["mktree"], Some(b"")).await?;
        let commit = in_repository(dir, &["commit-tree", &tree, "-m", "empty"], None).await?;
        Ok((blob, commit))
    }

    /// #385: `git` reads thousands of wants while it writes its answer to
    /// them, both far over a pipe's buffer, and is done well within its
    /// timeout. Written in full before the answer was read, they blocked
    /// `cat-file` and the cache until the timeout.
    #[tokio::test]
    async fn thousands_of_wants_are_read_while_the_answer_is_written() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (blob, _) = repository(dir.path()).await?;
        let mut input = String::new();
        for index in 0..WANTS {
            writeln!(input, "{index:040x}")?;
        }
        writeln!(input, "{blob}")?;
        let began = Instant::now();
        let output = in_repository(
            dir.path(),
            &["cat-file", "--batch-check"],
            Some(input.as_bytes()),
        )
        .await?;
        ensure!(
            output.lines().count() == WANTS + 1,
            "`cat-file` answered {} of {} wants",
            output.lines().count(),
            WANTS + 1
        );
        let missing = output
            .lines()
            .filter(|line| line.ends_with(" missing"))
            .count();
        ensure!(missing == WANTS, "{missing} wants missing, not {WANTS}");
        ensure!(
            output.lines().any(|line| line == format!("{blob} blob 7")),
            "the blob is not found: {}",
            output.lines().last().unwrap_or_default()
        );
        ensure!(began.elapsed() < BOUND, "it took {:?}", began.elapsed());
        Ok(())
    }

    /// A `git` that fails before it reads its input says why, not the broken
    /// pipe its input met.
    #[tokio::test]
    async fn a_git_that_fails_before_reading_its_input_says_why() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let nowhere = dir.path().join("no-repository");
        let input = vec![b'0'; 1 << 20];
        let failed = git(
            &[
                "--git-dir".as_ref(),
                nowhere.as_os_str(),
                "cat-file".as_ref(),
                "--batch-check".as_ref(),
            ],
            &[],
            Some(input),
            BOUND,
        )
        .await
        .err()
        .context("`git cat-file` in no repository succeeded")?;
        let said = format!("{failed:#}");
        ensure!(
            said.contains("not a git repository"),
            "the failure does not say git's reason: {said}"
        );
        Ok(())
    }

    /// #385: a mirror's lookup of thousands of wants tells the missing ones
    /// and whether a commit is among the rest; blobs alone need no history.
    #[tokio::test]
    async fn a_lookup_tells_missing_wants_and_commits_and_blobs_need_no_history() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mirror = dir.path().join("mirror.git");
        let (blob, commit) = repository(&mirror).await?;
        let store = Store::new(
            dir.path().to_path_buf(),
            "https://upstream.invalid".to_owned(),
            None,
            Duration::from_secs(1),
        );
        let mut wants: Vec<String> = (0..WANTS).map(|index| format!("{index:040x}")).collect();
        wants.push(blob.clone());
        let found = store
            .lookup(&mirror, &wants)
            .await
            .map_err(|why| anyhow::anyhow!("{why}"))?;
        ensure!(
            found.missing.len() == WANTS && !found.missing.contains(&blob),
            "{} wants found missing, not {WANTS}",
            found.missing.len()
        );
        ensure!(!found.commits, "a commit was found among a blob");

        let found = store
            .lookup(&mirror, std::slice::from_ref(&blob))
            .await
            .map_err(|why| anyhow::anyhow!("{why}"))?;
        ensure!(
            found.missing.is_empty() && !found.history(true),
            "a fetch of a blob the mirror has needs history"
        );
        let found = store
            .lookup(&mirror, &[blob, commit])
            .await
            .map_err(|why| anyhow::anyhow!("{why}"))?;
        ensure!(
            found.commits && found.history(true) && !found.history(false),
            "a history fetch of a commit the mirror has needs no history"
        );
        Ok(())
    }

    /// The log lines of a test, at every level.
    #[derive(Clone, Default)]
    struct Logged(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for Logged {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            super::lock(&self.0).extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// #385: a mirror whose objects cannot be read is a warning naming it,
    /// since the fetch then goes to GitHub; it was logged at debug only.
    #[tokio::test]
    async fn a_mirror_whose_objects_cannot_be_read_is_a_warning() -> Result<()> {
        let logged = Logged::default();
        let writer = logged.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish();
        let _logging = tracing::subscriber::set_default(subscriber);
        let dir = tempfile::tempdir()?;
        let mirror = dir.path().join("broken.git");
        std::fs::create_dir(&mirror)?;
        std::fs::write(mirror.join("HEAD"), "not a ref\n")?;
        let store = Store::new(
            dir.path().to_path_buf(),
            "https://upstream.invalid".to_owned(),
            None,
            Duration::from_secs(1),
        );
        let wants = vec!["0".repeat(40)];
        ensure!(
            matches!(
                store.lookup(&mirror, &wants).await,
                Err(super::NotReady::Unreadable)
            ),
            "a mirror that is not a repository was read"
        );
        let lines = String::from_utf8_lossy(&super::lock(&logged.0)).into_owned();
        ensure!(
            lines.lines().any(|line| line.contains(" WARN ")
                && line.contains(&mirror.display().to_string())
                && line.contains("not a git repository")),
            "no warning names the mirror and git's error; the log:\n{lines}"
        );
        Ok(())
    }

    /// A want the mirror lacks may be a commit: a fetch that asks for
    /// history needs it then.
    #[test]
    fn a_missing_want_needs_the_history_asked_for() -> Result<()> {
        let found = Found {
            missing: vec!["0".repeat(40)],
            commits: false,
        };
        ensure!(found.history(true) && !found.history(false));
        Ok(())
    }

    /// #385: a failed fetch is tried again after 2 s, then after 8 s, then
    /// given up; and never when the next attempt would start with less than
    /// the stall limit of its budget left.
    #[test]
    fn a_failed_fetch_is_tried_again_twice_within_its_budget() -> Result<()> {
        let waits = super::RETRY_WAITS;
        let stall = Duration::from_secs(60);
        let budget = super::REFRESH_TIMEOUT;
        let start = Duration::ZERO;
        ensure!(retry_wait(&waits, 1, start, stall, budget) == Some(Duration::from_secs(2)));
        ensure!(retry_wait(&waits, 2, start, stall, budget) == Some(Duration::from_secs(8)));
        ensure!(retry_wait(&waits, 3, start, stall, budget).is_none());
        ensure!(retry_wait(&waits, 0, start, stall, budget).is_none());
        let late = budget.saturating_sub(stall + Duration::from_secs(1));
        ensure!(retry_wait(&waits, 1, late, stall, budget).is_none());
        ensure!(retry_wait(&[], 1, start, stall, budget).is_none());
        Ok(())
    }
}
