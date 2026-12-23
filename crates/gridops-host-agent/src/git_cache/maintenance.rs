//! The mirrors' upkeep: once as the cache starts, then hourly.
//!
//! As the cache starts, every mirror an earlier run left is configured
//! ([`configure_all`]): its config is the cache's own and it holds no
//! reachability bitmap (#315). A job's first use of it does the same.
//! Every hour, each mirror drops the want refs not served for a week and,
//! when that or a refresh changed it, runs `git gc --prune=now` (writing no
//! bitmap) under its exclusive lock. Then, while the mirrors together are
//! over the size limit, the least recently used is removed whole; it fills
//! again on demand. What a crash left beside the mirrors (a new mirror half
//! made, a check's scratch repository, a replaced mirror) is removed once it
//! is [`LEFTOVER_AFTER`] old. The upkeep fetches nothing: the mirrors jobs
//! used recently are warmed by a task of their own, every few minutes
//! ([`super::warm`]), so a warm-up never waits on a `git gc` here.
//!
//! A mirror whose shared lock a runner keeps (one that stopped reading a
//! pack, say) is skipped for the pass after `LOCK_TIMEOUT`, so it can't stall
//! the upkeep of the others.

use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime},
};

use tokio::sync::OwnedRwLockWriteGuard;

use super::store::{Store, USED_MARKER, WANT_REFS, WORK_PREFIXES, configure, git};

const EVERY: Duration = Duration::from_hours(1);
/// A want ref not served for this long is dropped.
const UNSERVED_FOR: Duration = Duration::from_hours(7 * 24);
const GC_TIMEOUT: Duration = Duration::from_mins(30);
const GIT_TIMEOUT: Duration = Duration::from_mins(2);
/// How long a pass waits for a mirror's exclusive lock before it skips it.
const LOCK_TIMEOUT: Duration = Duration::from_secs(30);
/// What the store keeps beside the mirrors while it works is this old only
/// when a crash left it: a rebuild, the longest such work, is bounded by its
/// fetch's hour, its check's four half hours (two in memory, then two on disk
/// when the first did not finish) and its swap's wait.
const LEFTOVER_AFTER: Duration = Duration::from_hours(6);

pub(super) async fn run(store: Arc<Store>, max_bytes: u64) {
    let mut interval = tokio::time::interval_at(tokio::time::Instant::now() + EVERY, EVERY);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        interval.tick().await;
        pass(&store, max_bytes, LOCK_TIMEOUT).await;
    }
}

/// One pass: tidies every mirror, then evicts down to `max_bytes`, waiting at
/// most `lock_timeout` for each mirror's exclusive lock.
async fn pass(store: &Store, max_bytes: u64, lock_timeout: Duration) {
    remove_leftovers(&store.root, SystemTime::now()).await;
    let mirrors = mirrors(&store.root);
    for mirror in &mirrors {
        if let Err(error) = tidy(store, mirror, lock_timeout).await {
            tracing::warn!("Git cache: tidying {} failed: {error:#}", mirror.display());
        }
    }
    evict(store, mirrors, max_bytes, lock_timeout).await;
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

/// Drops the mirror's stale want refs, then collects its garbage if anything
/// changed, while nothing else uses it; nothing, if it stays in use for
/// `lock_timeout`.
async fn tidy(store: &Store, mirror: &Path, lock_timeout: Duration) -> anyhow::Result<()> {
    let Some(_exclusive) = exclusive(store, mirror, lock_timeout).await else {
        return Ok(());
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
    }
    if store.take_refreshed(mirror) || !stale.is_empty() {
        git(
            &[
                git_dir[0],
                git_dir[1],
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
        tracing::info!(
            "Git cache: collected the garbage of {} ({} unserved commit(s) dropped)",
            mirror.display(),
            stale.len()
        );
    }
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
mod tests {
    use std::{
        path::{Path, PathBuf},
        sync::Arc,
        time::{Duration, SystemTime},
    };

    use anyhow::{Context as _, Result, ensure};

    use super::{GIT_TIMEOUT, pass, size};
    use crate::git_cache::store::{Store, USED_MARKER, git};

    /// A bare mirror of `acme/<repo>` under `root`, 64 KiB, last used at
    /// `used`.
    async fn mirror(root: &Path, repo: &str, used: SystemTime) -> Result<PathBuf> {
        let path = root
            .join("mirrors")
            .join("github.com")
            .join("acme")
            .join(format!("{repo}.git"));
        std::fs::create_dir_all(&path)?;
        git(
            &[
                "init".as_ref(),
                "-q".as_ref(),
                "--bare".as_ref(),
                path.as_os_str(),
            ],
            &[],
            None,
            GIT_TIMEOUT,
        )
        .await?;
        std::fs::write(path.join("padding"), vec![0_u8; 64 << 10])?;
        std::fs::File::create(path.join(USED_MARKER))?.set_modified(used)?;
        Ok(path)
    }

    /// #303 AC4: a runner that stops reading a pack keeps its mirror's shared
    /// lock. A pass gives up on that mirror after the bound, in its tidy and
    /// in its eviction alike, and goes on: the next least recently used
    /// mirror is evicted in its place, the held one is left alone, and the
    /// next pass, the reader gone, takes it.
    #[tokio::test]
    async fn a_pass_skips_a_mirror_a_reader_holds_and_evicts_the_next_least_recently_used()
    -> Result<()> {
        let root_temp = tempfile::Builder::new()
            .prefix("gridops-git-cache-maintenance-")
            .tempdir()?;
        let root = root_temp.path().to_path_buf();
        skips_a_held_mirror(&root).await
    }

    async fn skips_a_held_mirror(root: &Path) -> Result<()> {
        const BOUND: Duration = Duration::from_millis(200);
        // Far less than the production bound, far more than two skips and a
        // few local git commands.
        const LIMIT: Duration = Duration::from_secs(20);
        let now = SystemTime::now();
        let hour = Duration::from_hours(1);
        let held = mirror(root, "held", now.checked_sub(hour * 2).context("clock")?).await?;
        let next = mirror(root, "next", now.checked_sub(hour).context("clock")?).await?;
        let store = Arc::new(Store::new(
            root.to_path_buf(),
            "https://github.invalid".to_owned(),
            None,
            crate::git_cache::DEFAULT_STALL_LIMIT,
        ));
        // Over the limit by one byte: removing either mirror is enough.
        let max_bytes = size(&held) + size(&next) - 1;

        let reader = Arc::clone(&store.locks(&held).access).read_owned().await;
        tokio::time::timeout(LIMIT, pass(&store, max_bytes, BOUND))
            .await
            .context("the pass waited for the mirror a reader holds instead of skipping it")?;
        ensure!(held.is_dir(), "the pass removed the mirror a reader holds");
        ensure!(
            !next.exists(),
            "the pass skipped the held mirror but did not evict the next least recently used"
        );

        drop(reader);
        tokio::time::timeout(LIMIT, pass(&store, 0, BOUND))
            .await
            .context("the pass waited for a mirror nobody holds")?;
        ensure!(
            !held.exists(),
            "once the reader was gone, the next pass did not evict the mirror it had skipped"
        );
        Ok(())
    }
}
