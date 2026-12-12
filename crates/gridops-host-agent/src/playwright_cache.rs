//! The Playwright browser cache (#304), under `<state dir>/playwright-cache`: the browser builds a
//! GitHub runner's jobs install with `npx playwright install`, or that the agent's own prefetch of a
//! new Playwright release installs ([`Prefetch`], #335), kept on the machine so the next runner
//! does not download them again, each verified by hash.
//!
//! - `store/<browser>-<revision>/`, Playwright's own layout (`chromium-1228`,
//!   `chromium_headless_shell-1228`, `firefox-5678`, `webkit-2100`, `ffmpeg-1011`), beside it the
//!   manifest `<browser>-<revision>.sha256` in the runner cache's format ([`crate::verified_tree`]).
//!   Its mtime is when it was harvested.
//! - `runners/<environment>/`: one runner's own folder (mode 0777), mounted read-write at
//!   `/gridops-playwright` and named by `PLAYWRIGHT_BROWSERS_PATH`. Nothing is copied into it (#357):
//!   each store entry with a manifest is bind-mounted read-only at
//!   `/gridops-playwright/<browser>-<revision>`, over the empty mount point Docker makes for it in
//!   this folder. A browser the job downloads lands in this folder itself; Cleanup harvests the
//!   complete installs in it into the store, then it is removed, mount points and all.
//! - `prefetch/<check>/`: one prefetch check's own folder (mode 0777), the only folder its
//!   container sees, at `/gridops-playwright`. A successful install in it is harvested like a
//!   runner's folder; it is removed when the check ends.
//! - `evicted/<browser>-<revision>-<id>/`: a store entry the hourly pass evicted while a runner
//!   container may still mount it. Eviction renames it here (a bind mount keeps referring to the
//!   renamed folder) and never deletes in place; a later pass deletes it once no container of the
//!   agent, in any state, mounts `store/<browser>-<revision>`. It is never counted against the cap.
//! - `staging/` and `removing/`: the agent's own work in progress, never counted or mounted.
//!
//! All six are in one folder, so every rename between them stays on one file system.
//!
//! This module needs no Docker. The Docker side (the mount at Start, the harvest at Cleanup, the
//! container listing for the hourly pass, the prefetch's containers) is in [`crate::docker`].

mod prefetch;

use std::{
    collections::HashSet,
    fs, io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex as StdMutex, PoisonError},
    time::{Duration, SystemTime},
};

use anyhow::{Context as _, Result};
use gridops_core::fleet::ids::PreparedEnvironmentId;
use tokio::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};

use crate::tree::{
    children, file_name, is_direct_child, is_real_dir, modified, older_than, remove_tree,
    shared_folder, still_is, tree_bytes, with_suffix,
};
use crate::verified_tree::{
    self, CopyError, PassSummary, Reason, place_harvest, stage_harvest, verify_entry,
};

pub(crate) use prefetch::{Check, Version, pinned_folders, prefetch_args};
pub use prefetch::{Prefetch, SIGHTING_INTERVAL, prefetch_enabled};

/// The cache's folder in the state directory.
const FOLDER: &str = "playwright-cache";
/// The limit when `GRIDOPS_AGENT_PLAYWRIGHT_CACHE_MAX_GB` is not set.
pub const DEFAULT_MAX_GB: u64 = 10;
/// Where a runner, or a prefetch container, sees its own folder.
const TARGET: &str = "/gridops-playwright";
/// The variable that points Playwright at it.
const VARIABLE: &str = "PLAYWRIGHT_BROWSERS_PATH";
/// Playwright's marker of a finished install, a regular file in the install's folder
/// (playwright-core 1.63.0, `markerFilePath`).
const COMPLETE: &str = "INSTALLATION_COMPLETE";
/// Playwright's marker of a passed host-dependency check. It is never harvested, so a later runner
/// (possibly of another image) runs Playwright's own check again.
const VALIDATED: &str = "DEPENDENCIES_VALIDATED";
/// A store entry is evicted this long after it was harvested.
const EXPIRES_AFTER: Duration = Duration::from_hours(30 * 24);

/// Whether `GRIDOPS_AGENT_PLAYWRIGHT_CACHE` turns the cache on: only the exact value `on` does.
/// Unset or anything else leaves runner containers exactly as they are without it.
pub fn enabled(value: Option<&str>) -> bool {
    value == Some("on")
}

/// Whether `name` is a Playwright install folder the store takes: `^[a-z_]+-[0-9]+$`, lowercase
/// letters and `_`, then `-`, then digits.
fn browser_name(name: &str) -> bool {
    name.split_once('-').is_some_and(|(browser, revision)| {
        !browser.is_empty()
            && browser
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte == b'_')
            && !revision.is_empty()
            && revision.bytes().all(|byte| byte.is_ascii_digit())
    })
}

/// A store entry and its manifest.
struct StoreEntry {
    name: String,
    dir: PathBuf,
    manifest: PathBuf,
}

impl StoreEntry {
    fn bytes(&self) -> u64 {
        verified_tree::entry_bytes(&self.dir, &self.manifest)
    }

    /// The entry's folder as it is now, to tell later whether it is still the same one: a
    /// harvest that replaced an evicted entry made a new folder.
    fn identity(&self) -> Option<fs::Metadata> {
        fs::symlink_metadata(&self.dir)
            .ok()
            .filter(fs::Metadata::is_dir)
    }

    fn is(&self, identity: &fs::Metadata) -> bool {
        still_is(&self.dir, identity)
    }
}

/// The Playwright cache of one agent. Clones share everything: the lock and the image of the last
/// runner prepared or started with the cache.
#[derive(Clone)]
pub struct PlaywrightCache {
    root: PathBuf,
    max_bytes: u64,
    /// Held shared by Start from listing the store entries it mounts until `docker start` has set
    /// up those mounts, so no entry is moved out of `store/` between being named and being mounted;
    /// held exclusively to evict an entry (move it into `evicted/`), to rename a harvest into the
    /// store, and while the hourly pass lists the containers and moves stale runner folders aside.
    /// The pass re-hashes under the shared side, so a Start never waits for a hash.
    lock: Arc<RwLock<()>>,
    /// The image of the last GitHub runner prepared or started with the cache: a throwaway
    /// container from it removes what a root job left in a runner's folder, and the prefetch
    /// (#335) runs in it.
    image: Arc<StdMutex<Option<String>>>,
}

impl PlaywrightCache {
    /// The cache at `<state_dir>/playwright-cache`, pruned above `max_bytes` of stored browsers.
    /// Nothing is created until it is used, so this needs no Tokio runtime.
    pub fn new(state_dir: PathBuf, max_bytes: u64) -> Self {
        Self {
            root: {
                let mut root = state_dir;
                root.push(FOLDER);
                root
            },
            max_bytes,
            lock: Arc::new(RwLock::new(())),
            image: Arc::new(StdMutex::new(None)),
        }
    }

    /// `<state dir>/playwright-cache`.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The limit above which the hourly pass evicts.
    pub fn max_bytes(&self) -> u64 {
        self.max_bytes
    }

    fn store(&self) -> PathBuf {
        self.root.join("store")
    }

    /// `<playwright-cache>/runners`, whose direct children are runners' own folders.
    pub(crate) fn runners_root(&self) -> PathBuf {
        self.root.join("runners")
    }

    fn runner_folder(&self, environment: PreparedEnvironmentId) -> PathBuf {
        self.runners_root().join(environment.to_string())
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

    /// What `docker create` gives a GitHub runner, as adjacent flag/value pairs: its own folder
    /// `runners/<environment>` bind-mounted read-write at `/gridops-playwright` (with `--mount`, so
    /// the daemon never creates a missing source as root); then each store entry that has a
    /// manifest, by name, bind-mounted read-only (`readonly`, which holds for a root job too) at
    /// `/gridops-playwright/<browser>-<revision>`, so Playwright finds it installed and nothing is
    /// copied (#357); and `PLAYWRIGHT_BROWSERS_PATH` pointing there. The same for a runner that
    /// shares the Docker socket: Playwright's path is not passed to job containers. It overrides an
    /// image's own `PLAYWRIGHT_BROWSERS_PATH` (pl-runner ships browsers in `/ms-playwright`), so
    /// those are hidden from the job. Lists the store but hashes nothing: the hourly pass verifies
    /// the store, and no job can write it.
    pub fn runner_args(&self, environment: PreparedEnvironmentId) -> Vec<String> {
        let mut args = vec![
            "--mount".into(),
            format!(
                "type=bind,source={},target={TARGET}",
                self.runner_folder(environment).display()
            ),
        ];
        for entry in self.mountable_entries() {
            args.extend([
                "--mount".into(),
                format!(
                    "type=bind,source={},target={TARGET}/{},readonly",
                    entry.dir.display(),
                    entry.name
                ),
            ]);
        }
        args.extend(["-e".into(), format!("{VARIABLE}={TARGET}")]);
        args
    }

    /// The shared side of the lock (see the field).
    pub(crate) async fn reading(&self) -> RwLockReadGuard<'_, ()> {
        self.lock.read().await
    }

    /// The exclusive side of the lock (see the field).
    pub(crate) async fn writing(&self) -> RwLockWriteGuard<'_, ()> {
        self.lock.write().await
    }

    /// Remembers the image of a runner prepared or started with the cache.
    pub(crate) fn remember_image(&self, image: &str) {
        *self.image.lock().unwrap_or_else(PoisonError::into_inner) = Some(image.to_owned());
    }

    /// The image of the last runner prepared or started with the cache, if one was.
    pub(crate) fn image(&self) -> Option<String> {
        self.image
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Every folder in the store, with the path its manifest has or would have.
    fn store_entries(&self) -> Vec<StoreEntry> {
        children(&self.store())
            .into_iter()
            .filter(|dir| is_real_dir(dir))
            .filter_map(|dir| {
                let name = file_name(&dir)?;
                Some(StoreEntry {
                    manifest: with_suffix(&dir, ".sha256"),
                    name,
                    dir,
                })
            })
            .collect()
    }

    /// The store entries a runner gets mounted, sorted by name: each whose name the store takes
    /// (so no `,` can reach a `--mount` value) and that has its manifest. One without a manifest
    /// (a crash between a harvest's two renames, or an eviction that could not move it aside) is
    /// left for the hourly pass.
    fn mountable_entries(&self) -> Vec<StoreEntry> {
        let mut entries: Vec<StoreEntry> = self
            .store_entries()
            .into_iter()
            .filter(|entry| {
                browser_name(&entry.name)
                    && fs::symlink_metadata(&entry.manifest)
                        .is_ok_and(|metadata| metadata.is_file())
            })
            .collect();
        entries.sort_by(|left, right| left.name.cmp(&right.name));
        entries
    }
}

/// Start and Cleanup. Prepare has no part: nothing is copied into a runner's folder (#357).
impl PlaywrightCache {
    /// Start's part, with the shared lock held by the caller until `docker start` has set up the
    /// mounts: creates the runner's own folder, answering its arguments ([`Self::runner_args`]).
    /// Never fails: a folder that cannot be created is logged and the runner gets no arguments.
    pub(crate) fn start_args(&self, environment: PreparedEnvironmentId) -> Vec<String> {
        let folder = self.runner_folder(environment);
        match shared_folder(&self.runners_root(), &folder) {
            Ok(()) => self.runner_args(environment),
            Err(error) => {
                tracing::warn!(
                    "Playwright cache: could not create the runner folder {}: {error}; the runner starts without cached browsers",
                    folder.display()
                );
                Vec::new()
            }
        }
    }

    /// The runner's own folder, when it exists: to remove after a failed Start.
    pub(crate) fn runner_folder_present(
        &self,
        environment: PreparedEnvironmentId,
    ) -> Option<PathBuf> {
        let folder = self.runner_folder(environment);
        is_real_dir(&folder).then_some(folder)
    }

    /// Of a runner container's mount sources, its own folder: the one that is a direct child of
    /// `runners/`. The read-only mounts of store entries (`store/<name>`) are never it, so Cleanup
    /// never harvests from, makes readable or removes a store entry.
    pub(crate) fn mounted_folder(&self, mounts: &[&str]) -> Option<PathBuf> {
        let root = self.runners_root();
        mounts
            .iter()
            .map(|mount| Path::new(mount.trim()))
            .find(|mount| is_direct_child(mount, &root))
            .map(Path::to_path_buf)
    }

    /// Harvest from a cleaned-up runner's own folder: each `<browser>-<revision>` folder in it
    /// (a real folder, never a link, with a name matching `^[a-z_]+-[0-9]+$`) that has Playwright's
    /// `INSTALLATION_COMPLETE` marker as a regular file, and that the store does not have, is
    /// copied, never following a link, while every file is hashed, into an agent-owned staging
    /// folder, leaving out `DEPENDENCIES_VALIDATED`; its manifest is written; and both are renamed
    /// into the store under the exclusive lock. An install holding an absolute link, a link that
    /// resolves outside it, or anything that is not a file, folder or link is refused whole. A
    /// partial install (no marker) is never harvested. Answers how many installs were stored. Run
    /// after `docker rm`, so no process of the job can still write.
    pub(crate) async fn harvest(&self, folder: &Path) -> Result<usize> {
        let mut stored = 0;
        if !is_real_dir(folder) {
            return Ok(stored);
        }
        for (name, install) in complete_installs(folder) {
            let target = self.store().join(&name);
            let manifest = with_suffix(&target, ".sha256");
            if fs::symlink_metadata(&target).is_ok() || fs::symlink_metadata(&manifest).is_ok() {
                continue;
            }
            let staging =
                verified_tree::new_staging(&self.staging(), "harvest").with_context(|| {
                    format!("creating a staging folder in {}", self.staging().display())
                })?;
            let (source, staged) = (install.clone(), staging.clone());
            let copied =
                tokio::task::spawn_blocking(move || stage_harvest(&source, &staged, &[VALIDATED]))
                    .await
                    .unwrap_or_else(|error| Err(CopyError::Target(io::Error::other(error))));
            match copied {
                Ok(()) => {
                    let _held = self.writing().await;
                    match place_harvest(&staging, &target, &manifest) {
                        Ok(true) => {
                            stored += 1;
                            tracing::info!(
                                "Playwright cache: harvested the browser {name} into the store"
                            );
                        }
                        Ok(false) => {}
                        Err(error) => {
                            tracing::warn!(
                                "Playwright cache: could not store the browser {name}: {error}"
                            );
                            verified_tree::remove_entry(&target, &manifest);
                        }
                    }
                }
                Err(CopyError::Source(_)) => tracing::warn!(
                    "Playwright cache: refused to harvest the browser {name} from {}: it holds an absolute link, a link out of it, a file that is not a regular file, or a file the agent cannot read",
                    install.display()
                ),
                Err(CopyError::Target(error)) => {
                    tracing::warn!(
                        "Playwright cache: could not harvest the browser {name}: {error}"
                    );
                }
            }
            let _ = remove_tree(&staging).await;
        }
        Ok(stored)
    }
}

/// The hourly pass. The Docker side, the container listing, is
/// [`crate::docker::check_playwright_cache`].
impl PlaywrightCache {
    /// Re-hashes every store entry under the shared lock, and evicts ([`Self::evict`]), under the
    /// exclusive lock and only if it is still the same entry, one that does not match
    /// (`hash-mismatch`), has no manifest (`no-manifest`) or was harvested over 30 days ago by its
    /// manifest's mtime (`expired`). Then removes orphan manifests and stale staging. Jobs cannot
    /// write the store (it is mounted read-only), so this is its only re-hash.
    pub(crate) async fn verify_and_expire(&self, summary: &mut PassSummary) {
        let now = SystemTime::now();
        for entry in self.store_entries() {
            let held = self.reading().await;
            let Some(identity) = entry.identity() else {
                continue;
            };
            let reason = if !entry.manifest.is_file() {
                Some(Reason::NoManifest)
            } else if modified(&entry.manifest)
                .is_ok_and(|harvested| older_than(now, harvested, EXPIRES_AFTER))
            {
                Some(Reason::Expired)
            } else {
                let (dir, manifest) = (entry.dir.clone(), entry.manifest.clone());
                match tokio::task::spawn_blocking(move || verify_entry(&dir, &manifest)).await {
                    Ok(Ok(())) => None,
                    Ok(Err(CopyError::Source(reason))) => Some(reason),
                    Ok(Err(CopyError::Target(error))) => {
                        tracing::warn!(
                            "Playwright cache: could not check the browser {}: {error}",
                            entry.name
                        );
                        None
                    }
                    Err(error) => {
                        tracing::warn!(
                            "Playwright cache: could not check the browser {}: {error}",
                            entry.name
                        );
                        None
                    }
                }
            };
            drop(held);
            if let Some(reason) = reason {
                let _held = self.writing().await;
                if entry.is(&identity) {
                    summary.add(self.evict(&entry, reason));
                }
            }
        }
        {
            let _held = self.writing().await;
            for file in children(&self.store()) {
                let orphan = file_name(&file)
                    .and_then(|name| name.strip_suffix(".sha256").map(str::to_owned))
                    .is_some_and(|entry| fs::symlink_metadata(self.store().join(entry)).is_err());
                if orphan {
                    let _ = fs::remove_file(&file);
                }
            }
        }
        verified_tree::remove_stale_staging(&self.staging(), now).await;
    }

    /// Under the exclusive lock, with `owned` the environments that have a container of the agent
    /// (in any state): renames each runner folder older than an hour whose environment is not
    /// among them to `removing/`, answering how many. The caller then removes everything in
    /// `removing/` outside the lock ([`Self::removal_leftovers`]).
    pub(crate) fn move_stale_runner_folders_aside(
        &self,
        owned: &HashSet<String>,
    ) -> io::Result<usize> {
        verified_tree::move_stale_aside(&self.runners_root(), &self.removing(), owned, |folder| {
            tracing::info!(
                "Playwright cache: removing the runner folder {}: no container of its runner, and older than an hour",
                folder.display()
            );
        })
    }

    /// Everything in `removing/`: runner folders moved aside, this pass or an earlier one whose
    /// removal did not finish.
    pub(crate) fn removal_leftovers(&self) -> Vec<PathBuf> {
        children(&self.removing())
    }

    /// Over the limit, evicts store entries oldest harvest first (by the manifest's mtime), until
    /// under 90% of it (`over-cap`). Only `store/` is measured and evicted from: runners' own
    /// folders, staging and evicted entries still mounted (`evicted/`) never count, and nothing
    /// outside `playwright-cache/` is ever touched.
    pub(crate) async fn enforce_cap(&self, summary: &mut PassSummary) {
        let store = self.store();
        let mut used = tokio::task::spawn_blocking(move || tree_bytes(&store))
            .await
            .unwrap_or(0);
        if used > self.max_bytes {
            let target = self.max_bytes - self.max_bytes / 10;
            tracing::info!(
                "Playwright cache {}: {used} bytes, over its limit of {} bytes; evicting down to {target} bytes",
                self.root.display(),
                self.max_bytes
            );
            // Each entry's identity is taken with the listing: a harvest may replace an evicted
            // entry under the same name before the lock is held, and the fresh one is kept.
            let mut entries: Vec<(SystemTime, StoreEntry, fs::Metadata)> = self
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
            entries.sort_by_key(|(at, _, _)| *at);
            for (_, entry, identity) in entries {
                if used <= target {
                    break;
                }
                let _held = self.writing().await;
                if is_real_dir(&entry.dir) && entry.is(&identity) {
                    let freed = self.evict(&entry, Reason::OverCap);
                    used = used.saturating_sub(freed);
                    summary.add(freed);
                }
            }
        }
        summary.used_bytes = used;
    }
}

/// A store entry evicted while a runner container may still mount it: its folder, moved aside into
/// `evicted/`, and the store path runners mounted it from.
pub(crate) struct Eviction {
    name: String,
    folder: PathBuf,
    source: PathBuf,
}

impl Eviction {
    /// `store/<browser>-<revision>`: the source a runner container's mount of it names. Docker
    /// keeps reporting the source as it was configured after the folder is moved aside.
    pub(crate) fn source(&self) -> &Path {
        &self.source
    }
}

/// Eviction (#357): an entry leaves the store at once, its files only once no runner mounts them.
impl PlaywrightCache {
    /// With the exclusive lock held by the caller: takes `entry` out of the store, logging why,
    /// and answers its bytes. Its folder is renamed into `evicted/<name>-<id>` and its manifest
    /// deleted, so no new Start mounts it. Nothing in it is deleted in place: a runner container
    /// may have it mounted, and a bind mount keeps referring to the renamed folder
    /// ([`Self::remove_unmounted_evictions`] deletes it later). A folder that cannot be moved aside
    /// stays in the store with no manifest, so no Start mounts it and the next pass tries again;
    /// then it answers 0.
    fn evict(&self, entry: &StoreEntry, reason: Reason) -> u64 {
        let bytes = entry.bytes();
        let aside =
            self.evicted()
                .join(format!("{}-{}", entry.name, uuid::Uuid::new_v4().simple()));
        let moved =
            fs::create_dir_all(self.evicted()).and_then(|()| fs::rename(&entry.dir, &aside));
        let _ = fs::remove_file(&entry.manifest);
        match moved {
            Ok(()) => {
                tracing::info!(
                    "Playwright cache: evicted the browser {} ({}), {bytes} bytes out of the store; its files are deleted once no runner mounts it",
                    entry.name,
                    reason.as_str()
                );
                bytes
            }
            Err(error) => {
                tracing::warn!(
                    "Playwright cache: evicted the browser {} ({}) but could not move its folder aside: {error}; it stays in the store with no manifest, so no runner gets it, and the next pass tries again",
                    entry.name,
                    reason.as_str()
                );
                0
            }
        }
    }

    /// The evicted entries waiting in `evicted/`. Only the hourly pass adds to it.
    pub(crate) fn evictions(&self) -> Vec<Eviction> {
        children(&self.evicted())
            .into_iter()
            .filter(|folder| is_real_dir(folder))
            .filter_map(|folder| {
                let aside = file_name(&folder)?;
                let name = aside
                    .rsplit_once('-')
                    .map_or(aside.as_str(), |(name, _)| name)
                    .to_owned();
                Some(Eviction {
                    source: self.store().join(&name),
                    name,
                    folder,
                })
            })
            .collect()
    }

    /// Deletes each of `evictions` whose source no container of the agent mounts. `mounted` holds
    /// the sources that a container of the agent, in any state, mounts, listed after `evictions`
    /// was: a container created since then mounts the store's current entry of that name, if any,
    /// never an evicted folder, so matching by name only ever keeps a folder longer. Needs no lock:
    /// only the pass that calls it evicts. Logs what it deleted and what still waits.
    pub(crate) async fn remove_unmounted_evictions(
        &self,
        evictions: Vec<Eviction>,
        mounted: &HashSet<PathBuf>,
    ) {
        let mut waiting = 0_usize;
        for eviction in evictions {
            if mounted.contains(&eviction.source) {
                waiting += 1;
                continue;
            }
            match remove_tree(&eviction.folder).await {
                Ok(()) => tracing::info!(
                    "Playwright cache: deleted the evicted browser {}: no runner mounts it any more",
                    eviction.name
                ),
                Err(error) => tracing::warn!(
                    "Playwright cache: could not delete the evicted browser {} at {}: {error}",
                    eviction.name,
                    eviction.folder.display()
                ),
            }
        }
        if waiting > 0 {
            tracing::info!(
                "Playwright cache: {waiting} evicted browsers wait in {} until no runner mounts them; they do not count against the limit",
                self.evicted().display()
            );
        }
    }
}

/// Every `<browser>-<revision>` folder in a runner's `folder` with a name the store takes and
/// Playwright's marker as a regular file; links are never followed.
fn complete_installs(folder: &Path) -> Vec<(String, PathBuf)> {
    children(folder)
        .into_iter()
        .filter_map(|install| {
            let name = file_name(&install).filter(|name| browser_name(name))?;
            let complete = is_real_dir(&install)
                && fs::symlink_metadata(install.join(COMPLETE))
                    .is_ok_and(|metadata| metadata.is_file());
            complete.then_some((name, install))
        })
        .collect()
}
