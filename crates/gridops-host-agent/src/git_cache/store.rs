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
//! one and swapped in. Whether a mirror is verified is kept in memory only,
//! so after a restart every mirror is checked again. No mirror writes or
//! reads a reachability bitmap ([`MIRROR_CONFIG`], [`UPLOAD_PACK_CONFIG`]).
//!
//! Each mirror has two locks. A refresh holds its `refresh` mutex, so one
//! runs at a time and concurrent jobs wait for it rather than start their
//! own. Serving, refreshing and checking hold its `access` lock shared;
//! maintenance (`git gc`, eviction) and a rebuild's swap hold it
//! exclusively.

use std::{
    collections::{HashMap, HashSet},
    ffi::OsStr,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant, SystemTime},
};

use anyhow::{Context as _, Result};
use secrecy::{ExposeSecret as _, SecretString};
use tokio::{
    io::{AsyncRead, AsyncReadExt as _, AsyncWriteExt as _},
    process::Command,
    sync::{OnceCell, OwnedRwLockReadGuard, OwnedRwLockWriteGuard, RwLock},
};

/// A refresh's transfer from the upstream that stays below this rate for the
/// stall limit is given up (`git`'s `http.lowSpeedLimit`): a slow first fetch
/// still runs to the end, a stalled one doesn't hold its job.
pub(super) const STALL_BYTES_PER_SECOND: u32 = 1_000;
/// The longest a refresh may take: a first fetch over a slow uplink is long.
const REFRESH_TIMEOUT: Duration = Duration::from_mins(60);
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
}

impl std::fmt::Display for NotReady {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Unreadable => "the mirror could not be read",
            Self::RefreshFailed => "refreshing the mirror failed",
            Self::StillMissing => "the mirror lacks an object asked for after a refresh",
            Self::StillShallow => "the mirror is still shallow after a refresh",
            Self::Unverified => "the mirror's history is not verified yet",
            Self::Rebuilding => "the mirror failed its check and is being rebuilt",
            Self::RebuildFailed => {
                "the mirror failed its check and rebuilding it failed; it is rebuilt again later"
            }
        })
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
}

pub(super) struct Store {
    pub(super) root: PathBuf,
    upstream: String,
    upstream_ca: Option<PathBuf>,
    /// See [`STALL_BYTES_PER_SECOND`].
    stall_limit: Duration,
    locks: Mutex<HashMap<PathBuf, Arc<Locks>>>,
    /// When each want ref of each mirror was last served or fetched.
    served: Mutex<HashMap<PathBuf, HashMap<String, Instant>>>,
    /// Mirrors refreshed since the last maintenance.
    refreshed: Mutex<HashSet<PathBuf>>,
    /// Whether each mirror's history may be served.
    verifications: Mutex<HashMap<PathBuf, Verification>>,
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
            locks: Mutex::new(HashMap::new()),
            served: Mutex::new(HashMap::new()),
            refreshed: Mutex::new(HashSet::new()),
            verifications: Mutex::new(HashMap::new()),
            started: Instant::now(),
        }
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
    /// when the fetch needs `history` beyond depth 1, is not shallow and is
    /// verified: refreshed once with `credential` when it falls short, the
    /// refresh shared with every job that asks meanwhile. Otherwise why not
    /// (a failed refresh, a real miss, a check or a rebuild under way):
    /// GitHub's to answer then.
    pub(super) async fn ready(
        self: &Arc<Self>,
        mirror: &Mirror,
        wants: &[String],
        history: bool,
        credential: Option<&SecretString>,
    ) -> Result<OwnedRwLockReadGuard<()>, NotReady> {
        let locks = self.locks(&mirror.path);
        let held = Arc::clone(&locks.access).read_owned().await;
        self.open(&mirror.path).await;
        let missing = self.missing(&mirror.path, wants).await?;
        if missing.is_empty() && !(history && shallow(&mirror.path)) {
            return self.servable(mirror, wants, history, credential, held);
        }
        drop(held);
        // One refresh at a time per repository: a job that comes while one
        // runs waits for it, then finds the objects.
        let refreshing = Arc::clone(&locks.refresh).lock_owned().await;
        let held = Arc::clone(&locks.access).read_owned().await;
        let missing = self.missing(&mirror.path, wants).await?;
        let deepen = history && shallow(&mirror.path);
        if missing.is_empty() && !deepen {
            drop(refreshing);
            return self.servable(mirror, wants, history, credential, held);
        }
        // Making a shallow mirror whole fetches the history of what it has;
        // the wants, though present, anchor that history under want refs.
        let fetch = if missing.is_empty() {
            wants.to_vec()
        } else {
            missing
        };
        // Its own task, so the jobs waiting on it still get it when the one
        // that started it gives up.
        let task = tokio::spawn({
            let (store, mirror, credential) =
                (Arc::clone(self), mirror.clone(), credential.cloned());
            async move {
                let result = store
                    .refresh(&mirror, &fetch, history, credential.as_ref())
                    .await;
                drop(refreshing);
                (result, held)
            }
        });
        let (result, held) = task.await.map_err(|_| NotReady::RefreshFailed)?;
        if let Err(error) = result {
            tracing::warn!(
                "Git cache: refreshing {} failed, passing the fetch to GitHub: {error:#}",
                mirror.name()
            );
            return Err(NotReady::RefreshFailed);
        }
        if !self.missing(&mirror.path, wants).await?.is_empty() {
            return Err(NotReady::StillMissing);
        }
        if history && shallow(&mirror.path) {
            return Err(NotReady::StillShallow);
        }
        self.servable(mirror, wants, history, credential, held)
    }

    /// `held`, for serving a fetch from a mirror that has every object it
    /// asks for, when the fetch needs no `history` or the mirror is verified
    /// since it last changed. Otherwise the fetch goes to GitHub, never
    /// waiting, and a check, or for a mirror that failed one a rebuild with
    /// the job's `credential`, starts in the background unless one runs.
    fn servable(
        self: &Arc<Self>,
        mirror: &Mirror,
        wants: &[String],
        history: bool,
        credential: Option<&SecretString>,
        held: OwnedRwLockReadGuard<()>,
    ) -> Result<OwnedRwLockReadGuard<()>, NotReady> {
        if !history {
            return Ok(held);
        }
        match self.next(&mirror.path) {
            Next::Serve => Ok(held),
            Next::Verify(generation) => {
                tokio::spawn(Arc::clone(self).verify(mirror.clone(), generation));
                Err(NotReady::Unverified)
            }
            Next::Rebuild => {
                tokio::spawn(Arc::clone(self).rebuild(
                    mirror.clone(),
                    wants.to_vec(),
                    credential.cloned(),
                ));
                Err(NotReady::Rebuilding)
            }
            Next::Decline(why) => Err(why),
        }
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
    }

    /// Checks `mirror` as it is at `generation`, holding its shared lock,
    /// and records the result: verified at that generation, or broken, so
    /// the next history fetch rebuilds it. The check needs no credential.
    async fn verify(self: Arc<Self>, mirror: Mirror, generation: u64) {
        let began = Instant::now();
        let held = Arc::clone(&self.locks(&mirror.path).access)
            .read_owned()
            .await;
        // Evicted meanwhile: there is nothing to check.
        let result = if mirror.path.join("HEAD").is_file() {
            Some(check(&mirror.path).await)
        } else {
            None
        };
        drop(held);
        let mut verifications = lock(&self.verifications);
        let verification = verifications.entry(mirror.path.clone()).or_default();
        verification.checking = false;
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
            self.fetch(&staging, mirror, wants, None, credential)
                .await?;
            check(&staging).await.map_err(|failure| {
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
        if !path.join("HEAD").is_file() {
            return Ok(wants.to_vec());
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
            tracing::debug!(
                "Git cache: cannot read the objects of {}: {error:#}",
                path.display()
            );
            NotReady::Unreadable
        })?;
        Ok(output
            .lines()
            .filter_map(|line| line.strip_suffix(" missing"))
            .map(str::to_owned)
            .collect())
    }

    /// Fetches `objects` into the mirror, each to its own want ref, creating
    /// the mirror first if need be: at depth 1 while it is shallow (or empty)
    /// and no `history` is needed; `--unshallow`, once, when `history` is
    /// needed of a shallow mirror, with its shallow commits; incrementally,
    /// with no depth, once it is whole. The mirror's history is unverified
    /// after it.
    async fn refresh(
        &self,
        mirror: &Mirror,
        objects: &[String],
        history: bool,
        credential: Option<&SecretString>,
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
        let mut result = self
            .fetch(&mirror.path, mirror, &fetched, depth, credential)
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
                .fetch(&mirror.path, mirror, &fetched, depth, credential)
                .await;
        }
        result?;
        // What a job asked for counts as served now; the shallow commits
        // fetched again with it keep their own clocks.
        let now = Instant::now();
        lock(&self.served)
            .entry(mirror.path.clone())
            .or_default()
            .extend(objects.iter().map(|sha| (sha.clone(), now)));
        lock(&self.refreshed).insert(mirror.path.clone());
        self.unverify(&mirror.path);
        touch(&mirror.path);
        tracing::info!(
            "Git cache: fetched {} wanted object(s) of {} into its mirror {how} in {:.1}s",
            fetched.len(),
            mirror.name(),
            began.elapsed().as_secs_f64()
        );
        Ok(())
    }

    /// Fetches `objects` of `mirror`'s repository from GitHub into the
    /// repository at `git_dir` (the mirror, or a rebuild's new one), each to
    /// its own want ref, with `depth` (`--depth=1`, `--unshallow`, or none
    /// for whole history). The job's header reaches `git` only through its
    /// environment.
    async fn fetch(
        &self,
        git_dir: &Path,
        mirror: &Mirror,
        objects: &[String],
        depth: Option<&str>,
        credential: Option<&SecretString>,
    ) -> Result<()> {
        let url = format!("{}/{}/{}.git", self.upstream, mirror.owner, mirror.repo);
        let refspecs: Vec<String> = objects
            .iter()
            .map(|sha| format!("+{sha}:{WANT_REFS}{sha}"))
            .collect();
        let mut args: Vec<&OsStr> = vec![
            "--git-dir".as_ref(),
            git_dir.as_os_str(),
            "fetch".as_ref(),
            "--quiet".as_ref(),
        ];
        args.extend(depth.map(OsStr::new));
        args.extend([OsStr::new("--no-tags"), OsStr::new(&url)]);
        args.extend(refspecs.iter().map(OsStr::new));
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
        git(&args, &config, None, REFRESH_TIMEOUT).await?;
        Ok(())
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

    /// Records that the mirror at `path` served `wants`.
    pub(super) fn used(&self, path: &Path, wants: &[String]) {
        let now = Instant::now();
        lock(&self.served)
            .entry(path.to_path_buf())
            .or_default()
            .extend(wants.iter().map(|sha| (sha.clone(), now)));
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
        }
    }

    /// Whether the mirror at `path` was refreshed since this was last asked.
    pub(super) fn take_refreshed(&self, path: &Path) -> bool {
        lock(&self.refreshed).remove(path)
    }
}

/// Whether the mirror at `path` is shallow: git keeps the commits whose
/// parents it lacks in its `shallow` file, and removes the file when there
/// are none.
fn shallow(path: &Path) -> bool {
    path.join("shallow").is_file()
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
/// repository beside the mirror and found connected there by `git fsck`. A
/// mirror that holds a reachability bitmap fails whatever its pack: no
/// mirror may hold one, so one there was written outside the cache's
/// control.
async fn check(path: &Path) -> Result<(), Failure> {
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
    let parent = path.parent().context("a mirror has a parent")?;
    let scratch = parent.join(format!("{VERIFYING}{}", uuid::Uuid::new_v4()));
    let result = check_pack(path, &scratch, &wants).await;
    let _ = tokio::fs::remove_dir_all(&scratch).await;
    result
}

/// [`check`]'s pack of `wants` from the mirror at `path`, read into a new
/// repository at `scratch` and checked there.
async fn check_pack(path: &Path, scratch: &Path, wants: &[&str]) -> Result<(), Failure> {
    git(
        &[
            "init".as_ref(),
            "--quiet".as_ref(),
            "--bare".as_ref(),
            scratch.as_os_str(),
        ],
        &[],
        None,
        GIT_TIMEOUT,
    )
    .await?;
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
            let copied = tokio::io::copy(&mut pack, &mut index_input).await;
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
        let mut child = command
            .spawn()
            .context("couldn't run `git`; is it installed and on the agent user's PATH?")?;
        if let (Some(mut stdin), Some(input)) = (child.stdin.take(), input) {
            stdin.write_all(&input).await?;
        }
        Ok::<_, anyhow::Error>(child.wait_with_output().await?)
    };
    let output = tokio::time::timeout(timeout, run)
        .await
        .context(format!("`git` took over {timeout:?}"))??;
    let what = args
        .iter()
        .map(|arg| arg.to_string_lossy())
        .find(|arg| !arg.starts_with('-') && !arg.starts_with('/'))
        .unwrap_or_default();
    anyhow::ensure!(
        output.status.success(),
        "`git {what}` failed: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(test)]
mod stall_tests {
    use std::time::Duration;

    use super::stall_config;

    /// The refresh's `git fetch` gives a transfer up below 1 KB/s for the
    /// default 60 s: a slow first fetch over Io's ~1 MB/s uplink is far above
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
