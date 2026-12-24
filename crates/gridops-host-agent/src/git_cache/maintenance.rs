//! The mirrors' upkeep: once as the cache starts, then hourly.
//!
//! As the cache starts, every mirror an earlier run left is configured
//! ([`configure_all`]): its config is the cache's own and it holds no
//! reachability bitmap (#315). A job's first use of it does the same.
//! Every hour, each mirror drops the want refs not served for a week under
//! its exclusive lock. Then, while the mirrors together are over the size
//! limit, the least recently used is removed whole; it fills again on demand.
//! What a crash left beside the mirrors (a new mirror half made, a check's
//! scratch repository, a replaced mirror) is removed once it is
//! [`LEFTOVER_AFTER`] old. The upkeep fetches nothing: the mirrors jobs used
//! recently are warmed by a task of their own, every few minutes
//! ([`super::warm`]).
//!
//! `git gc --prune=now` rewrites a whole mirror, so it runs last, and only on
//! a mirror that is due ([`due`], #413): one with as many loose objects or
//! packs as git itself would collect at, or one not collected for a day that
//! has anything to collect. When its last `gc` finished is the time of a file
//! in the mirror ([`GC_MARKER`]), so a restart does not begin the day again.
//! It waits for a quiet moment, when no runner or job is starting
//! ([`Starts`]), up to a bound for the whole pass. While it waits it holds no
//! lock, and it takes a mirror's lock only when it is free, never by queueing
//! for it, so it delays no fetch. It writes no reachability bitmap.
//!
//! A mirror whose shared lock a runner keeps (one that stopped reading a
//! pack, say) is skipped for the pass after the lock timeout, so it can't stall
//! the upkeep of the others.

use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};

use anyhow::Context as _;
use tokio::sync::OwnedRwLockWriteGuard;

use super::store::{Store, USED_MARKER, WANT_REFS, WORK_PREFIXES, configure, git};
use crate::{
    activity::{self, Starts},
    tree::touch,
};

const EVERY: Duration = Duration::from_hours(1);
/// A want ref not served for this long is dropped.
const UNSERVED_FOR: Duration = Duration::from_hours(7 * 24);
const GC_TIMEOUT: Duration = Duration::from_mins(30);
const GIT_TIMEOUT: Duration = Duration::from_mins(2);
/// What the store keeps beside the mirrors while it works is this old only
/// when a crash left it: a rebuild, the longest such work, is bounded by its
/// fetch's hour, its check's four half hours (two in memory, then two on disk
/// when the first did not finish) and its swap's wait.
const LEFTOVER_AFTER: Duration = Duration::from_hours(6);
/// An empty file in a mirror, dated when its last `git gc` finished, or when
/// a pass first saw the mirror.
const GC_MARKER: &str = "gridops-gc";
/// An empty file in a mirror that has dropped want refs since its last
/// `git gc`: their objects may be in its one pack, where nothing else shows
/// that there is something to collect.
const DROPPED_MARKER: &str = "gridops-dropped";

/// When a pass runs `git gc` on a mirror, and how long it waits.
struct Policy {
    /// How long a pass waits for a mirror's exclusive lock, to drop its want
    /// refs, to evict it or, after `bound`, to collect it, before it skips it.
    lock_timeout: Duration,
    /// A mirror with this many loose objects is due.
    loose_objects: u64,
    /// A mirror with this many packs is due.
    packs: u64,
    /// A mirror with anything to collect is due this long after its last
    /// `git gc`.
    longest: Duration,
    /// How long nothing may have started before a moment counts as quiet.
    quiet: Duration,
    /// The longest a pass waits in all, for quiet moments and for mirrors in
    /// use, from its first wait. A mirror in use then gets `lock_timeout` more.
    bound: Duration,
    /// How long until a pass tries again to lock a mirror in use.
    retry: Duration,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            lock_timeout: Duration::from_secs(30),
            // git's own limits for `git gc --auto`, `gc.auto` and
            // `gc.autoPackLimit`, which the mirrors turn off only so that git
            // never starts one itself. They bound what a fetch searches.
            loose_objects: 6_700,
            packs: 50,
            longest: Duration::from_hours(24),
            // A job's checkout and installs.
            quiet: Duration::from_mins(5),
            // Leaves a long `git gc` room within the pass's hour.
            bound: Duration::from_mins(30),
            retry: Duration::from_secs(5),
        }
    }
}

pub(super) async fn run(store: Arc<Store>, max_bytes: u64) {
    let mut interval = tokio::time::interval_at(tokio::time::Instant::now() + EVERY, EVERY);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        interval.tick().await;
        upkeep(&store, max_bytes, &Policy::default(), activity::starts()).await;
    }
}

/// One pass: tidies every mirror, evicts down to `max_bytes`, then collects
/// the garbage of the mirrors due for it, at quiet moments by `starts`.
async fn upkeep(store: &Store, max_bytes: u64, policy: &Policy, starts: &Starts) {
    remove_leftovers(&store.root, SystemTime::now()).await;
    let mirrors = mirrors(&store.root);
    let mut to_collect = Vec::new();
    for mirror in &mirrors {
        match tidy(store, mirror, policy).await {
            Ok(true) => to_collect.push(mirror.clone()),
            Ok(false) => {}
            Err(error) => {
                tracing::warn!("Git cache: tidying {} failed: {error:#}", mirror.display());
            }
        }
    }
    evict(store, mirrors, max_bytes, policy.lock_timeout).await;
    collect(store, to_collect, policy, starts).await;
}

/// `mirror`'s exclusive lock, or `None` when a holder of its shared lock
/// keeps it past `bound`: the pass skips that mirror until the next one.
async fn exclusive(
    store: &Store,
    mirror: &Path,
    bound: Duration,
) -> Option<OwnedRwLockWriteGuard<()>> {
    let exclusive = store.exclusive(mirror, bound).await;
    if exclusive.is_none() {
        tracing::debug!(
            "Git cache: {} is still in use after {bound:?}; skipping it until the next pass",
            mirror.display()
        );
    }
    exclusive
}

/// Configures every mirror an earlier run left ([`configure`]), each under
/// its shared lock, so none keeps a bitmap or the config of an earlier build
/// until a job first uses it. A mirror it cannot configure is logged and
/// passed over.
pub(super) async fn configure_all(store: &Store) {
    for mirror in mirrors(&store.root) {
        let _held = Arc::clone(&store.locks(&mirror).access).read_owned().await;
        if !mirror.join("HEAD").is_file() {
            continue;
        }
        if let Err(error) = configure(&mirror).await {
            tracing::warn!(
                "Git cache: configuring the mirror {} failed: {error:#}",
                mirror.display()
            );
        }
    }
}

/// The directories in `path`.
fn directories(path: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(path)
        .map(|entries| {
            entries
                .flatten()
                .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
                .map(|entry| entry.path())
                .collect()
        })
        .unwrap_or_default()
}

/// Whether `path` is one of the directories the store keeps beside the
/// mirrors while it works ([`WORK_PREFIXES`]).
fn work(path: &Path) -> bool {
    path.file_name()
        .and_then(OsStr::to_str)
        .is_some_and(|name| WORK_PREFIXES.iter().any(|prefix| name.starts_with(prefix)))
}

/// Removes the directories beside the mirrors that a crash left: the
/// store's work directories ([`work`]) older than [`LEFTOVER_AFTER`] at
/// `now`.
async fn remove_leftovers(root: &Path, now: SystemTime) {
    let leftovers: Vec<PathBuf> = directories(&root.join("mirrors").join("github.com"))
        .iter()
        .flat_map(|owner| directories(owner))
        .filter(|path| work(path))
        .filter(|path| {
            std::fs::metadata(path)
                .and_then(|metadata| metadata.modified())
                .is_ok_and(|made| {
                    now.duration_since(made)
                        .is_ok_and(|age| age >= LEFTOVER_AFTER)
                })
        })
        .collect();
    for leftover in leftovers {
        match tokio::fs::remove_dir_all(&leftover).await {
            Ok(()) => tracing::info!(
                "Git cache: removed {}, which a crash left",
                leftover.display()
            ),
            Err(error) => {
                tracing::warn!("Git cache: cannot remove {}: {error}", leftover.display());
            }
        }
    }
}

/// Every mirror under `root`: `mirrors/github.com/<owner>/<repo>.git`.
fn mirrors(root: &Path) -> Vec<PathBuf> {
    directories(&root.join("mirrors").join("github.com"))
        .iter()
        .flat_map(|owner| directories(owner))
        .filter(|repo| !work(repo) && repo.extension().is_some_and(|extension| extension == "git"))
        .collect()
}

/// Drops the mirror's stale want refs while nothing else uses it, and answers
/// whether it is due for `git gc`; neither, if it stays in use for the lock
/// timeout.
async fn tidy(store: &Store, mirror: &Path, policy: &Policy) -> anyhow::Result<bool> {
    let Some(_exclusive) = exclusive(store, mirror, policy.lock_timeout).await else {
        return Ok(false);
    };
    let git_dir = ["--git-dir".as_ref(), mirror.as_os_str()];
    let refs = git(
        &[
            git_dir[0],
            git_dir[1],
            "for-each-ref".as_ref(),
            "--format=%(refname)".as_ref(),
            WANT_REFS.as_ref(),
        ],
        &[],
        None,
        GIT_TIMEOUT,
    )
    .await?;
    let stale: Vec<String> = refs
        .lines()
        .filter_map(|name| name.strip_prefix(WANT_REFS))
        .filter(|sha| store.last_served(mirror, sha).elapsed() >= UNSERVED_FOR)
        .map(str::to_owned)
        .collect();
    if !stale.is_empty() {
        let deletions = stale.iter().fold(String::new(), |mut lines, sha| {
            lines.push_str("delete ");
            lines.push_str(WANT_REFS);
            lines.push_str(sha);
            lines.push('\n');
            lines
        });
        // First, so a crash between the two leaves it known.
        touch(&mirror.join(DROPPED_MARKER)).context("cannot record that want refs are dropped")?;
        git(
            &[
                git_dir[0],
                git_dir[1],
                "update-ref".as_ref(),
                "--stdin".as_ref(),
            ],
            &[],
            Some(deletions.into_bytes()),
            GIT_TIMEOUT,
        )
        .await?;
        store.forget(mirror, Some(&stale));
        tracing::info!(
            "Git cache: dropped {} unserved commit(s) of {}; its next `git gc` removes them",
            stale.len(),
            mirror.display()
        );
    }
    Ok(due(mirror, policy).await?.is_some())
}

/// Why a mirror is due for `git gc`.
enum Due {
    /// It has as many loose objects or packs as the policy allows.
    Size { loose_objects: u64, packs: u64 },
    /// Its last `git gc` was this long ago, longer than the policy allows, or
    /// its marker is in the future, and it has something to collect.
    Interval(Option<Duration>),
}

impl std::fmt::Display for Due {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Size {
                loose_objects,
                packs,
            } => write!(f, "it had {loose_objects} loose objects and {packs} packs"),
            Self::Interval(Some(age)) => {
                write!(f, "its last was {} h ago", age.as_secs() / 3600)
            }
            Self::Interval(None) => f.write_str("its last is dated in the future"),
        }
    }
}

/// Whether the mirror is due for `git gc`, and why. Its caller holds its
/// exclusive lock. A mirror without a marker gets one: its interval starts
/// now.
async fn due(mirror: &Path, policy: &Policy) -> anyhow::Result<Option<Due>> {
    let counted = git(
        &[
            "--git-dir".as_ref(),
            mirror.as_os_str(),
            "count-objects".as_ref(),
            "-v".as_ref(),
        ],
        &[],
        None,
        GIT_TIMEOUT,
    )
    .await?;
    let figure = |name: &str| {
        counted
            .lines()
            .filter_map(|line| line.split_once(": "))
            .find(|(key, _)| *key == name)
            .and_then(|(_, value)| value.parse::<u64>().ok())
            .with_context(|| format!("`git count-objects` gave no {name}"))
    };
    let (loose_objects, packs) = (figure("count")?, figure("packs")?);
    let marker = mirror.join(GC_MARKER);
    let last = match std::fs::metadata(&marker) {
        Ok(metadata) => Some(metadata.modified()?),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            touch(&marker).context("cannot start the interval of its `git gc`")?;
            None
        }
        Err(error) => return Err(error).context("cannot read when its last `git gc` was"),
    };
    if loose_objects >= policy.loose_objects || packs >= policy.packs {
        return Ok(Some(Due::Size {
            loose_objects,
            packs,
        }));
    }
    let something = loose_objects > 0 || packs > 1 || mirror.join(DROPPED_MARKER).exists();
    let Some(last) = last.filter(|_| something) else {
        return Ok(None);
    };
    // An error: a marker in the future, from a clock that was set back.
    let age = SystemTime::now().duration_since(last).ok();
    Ok(age
        .is_none_or(|age| age >= policy.longest)
        .then_some(Due::Interval(age)))
}

/// Collects the garbage of `mirrors`, one at a time, each at a quiet moment
/// or once the pass has waited for the policy's bound. One still in use then
/// is left for the next pass.
async fn collect(store: &Store, mirrors: Vec<PathBuf>, policy: &Policy, starts: &Starts) {
    // When the pass stops waiting: set by its first wait, for all of them.
    let mut until = None;
    for mirror in mirrors {
        let began = Instant::now();
        let Some(_exclusive) = at_quiet_moment(store, &mirror, policy, starts, &mut until).await
        else {
            tracing::info!(
                "Git cache: {} was still in use when the pass's {} min for waiting had passed; its `git gc` is left for the next pass",
                mirror.display(),
                policy.bound.as_secs() / 60
            );
            continue;
        };
        let waited = if passed(until) {
            format!(
                "without a quiet moment, since the pass's {} min for waiting had passed",
                policy.bound.as_secs() / 60
            )
        } else {
            format!(
                "after waiting {} s for a quiet moment",
                began.elapsed().as_secs()
            )
        };
        if let Err(error) = collect_garbage(&mirror, policy, &waited).await {
            tracing::warn!(
                "Git cache: collecting the garbage of {} failed: {error:#}",
                mirror.display()
            );
        }
    }
}

/// Whether the pass has waited for as long as it may.
fn passed(until: Option<Instant>) -> bool {
    until.is_some_and(|until| Instant::now() >= until)
}

/// The mirror's exclusive lock, taken at a quiet moment or, once `until` has
/// passed, at any; `None` when the mirror stays in use for the policy's
/// `lock_timeout` then: a fetch that holds it at that very moment is no reason
/// to leave it for an hour. The first wait sets
/// `until`. Nothing is held while it waits, and the lock is only ever taken
/// when it is free: a writer that queued for it would hold up every new fetch
/// of the mirror.
async fn at_quiet_moment(
    store: &Store,
    mirror: &Path,
    policy: &Policy,
    starts: &Starts,
    until: &mut Option<Instant>,
) -> Option<OwnedRwLockWriteGuard<()>> {
    let access = Arc::clone(&store.locks(mirror).access);
    let mut give_up = None;
    loop {
        let late = passed(*until);
        let ready = || late || starts.quiet(policy.quiet);
        // Asked again with the lock in hand: a job may have started.
        if ready()
            && let Ok(held) = Arc::clone(&access).try_write_owned()
            && ready()
        {
            return Some(held);
        }
        let now = Instant::now();
        if late {
            let give_up = *give_up.get_or_insert(now + policy.lock_timeout);
            if now >= give_up {
                return None;
            }
            tokio::time::sleep_until(give_up.min(now + policy.retry).into()).await;
            continue;
        }
        let until = *until.get_or_insert(now + policy.bound);
        if starts.quiet(policy.quiet) {
            tokio::time::sleep_until(until.min(now + policy.retry).into()).await;
        } else {
            starts.wait_for_quiet(policy.quiet, until).await;
        }
    }
}

/// Runs `git gc` on the mirror and dates its marker, if it is still there (it
/// may have been evicted) and still due (it may have been rebuilt). Its
/// caller holds its exclusive lock and says how it `waited`.
async fn collect_garbage(mirror: &Path, policy: &Policy, waited: &str) -> anyhow::Result<()> {
    if !mirror.join("HEAD").is_file() {
        return Ok(());
    }
    let Some(why) = due(mirror, policy).await? else {
        return Ok(());
    };
    let began = Instant::now();
    git(
        &[
            "--git-dir".as_ref(),
            mirror.as_os_str(),
            "gc".as_ref(),
            "--quiet".as_ref(),
            "--prune=now".as_ref(),
        ],
        // Whatever the mirror's own config says (#315).
        &[("repack.writeBitmaps", "false".to_owned())],
        None,
        GC_TIMEOUT,
    )
    .await?;
    touch(&mirror.join(GC_MARKER)).context("cannot record its `git gc`")?;
    match std::fs::remove_file(mirror.join(DROPPED_MARKER)) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            return Err(error).context("cannot forget its dropped want refs");
        }
        _ => {}
    }
    tracing::info!(
        "Git cache: collected the garbage of {} in {:.1}s ({why}), {waited}",
        mirror.display(),
        began.elapsed().as_secs_f64()
    );
    Ok(())
}

/// While the mirrors are over `max_bytes`, removes the least recently used,
/// passing over one that stays in use for `lock_timeout`.
async fn evict(store: &Store, mirrors: Vec<PathBuf>, max_bytes: u64, lock_timeout: Duration) {
    let Ok(mut measured) = tokio::task::spawn_blocking(move || {
        mirrors
            .into_iter()
            .map(|mirror| {
                let size = size(&mirror);
                let used = last_used(&mirror);
                (mirror, size, used)
            })
            .collect::<Vec<_>>()
    })
    .await
    else {
        return;
    };
    let mut total: u64 = measured.iter().map(|(_, size, _)| size).sum();
    if total <= max_bytes {
        return;
    }
    measured.sort_by_key(|(_, _, used)| *used);
    for (mirror, size, _) in measured {
        if total <= max_bytes {
            break;
        }
        let Some(_exclusive) = exclusive(store, &mirror, lock_timeout).await else {
            continue;
        };
        let removing = mirror.clone();
        match tokio::task::spawn_blocking(move || std::fs::remove_dir_all(removing)).await {
            Ok(Ok(())) => {
                store.forget(&mirror, None);
                total = total.saturating_sub(size);
                tracing::info!(
                    "Git cache: removed {} ({} MiB, least recently used) to stay under {} MiB",
                    mirror.display(),
                    size >> 20,
                    max_bytes >> 20
                );
            }
            Ok(Err(error)) => {
                tracing::warn!("Git cache: cannot remove {}: {error}", mirror.display());
            }
            Err(error) => {
                tracing::warn!("Git cache: removing {} failed: {error}", mirror.display());
            }
        }
    }
}

/// When the mirror last served or was refreshed.
fn last_used(mirror: &Path) -> SystemTime {
    std::fs::metadata(mirror.join(USED_MARKER))
        .or_else(|_| std::fs::metadata(mirror))
        .and_then(|metadata| metadata.modified())
        .unwrap_or(SystemTime::UNIX_EPOCH)
}

/// The bytes of every file under `path`.
pub(super) fn size(path: &Path) -> u64 {
    let mut total = 0;
    let mut pending = vec![path.to_path_buf()];
    while let Some(directory) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            if metadata.is_dir() {
                pending.push(entry.path());
            } else {
                total += metadata.len();
            }
        }
    }
    total
}

#[cfg(test)]
pub(super) mod tests;
