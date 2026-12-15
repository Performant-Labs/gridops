//! The shared host package cache (#298): `<state dir>/package-cache`, which every GitHub runner
//! container the agent creates gets read-write at `/gridops-cache`, with `npm_config_cache`,
//! `CARGO_HOME` and Composer's `COMPOSER_CACHE_FILES_DIR` and `COMPOSER_CACHE_REPO_DIR` (#391)
//! pointing its jobs into it, so a machine downloads each npm package, crate and Composer archive
//! once rather than once per job. A `container:` job gets the same variables when its workflow
//! opts in ([`crate::container_job`]).
//!
//! This module holds the parts that need no Docker: the setting, the paths, the folders, the
//! arguments a runner gets, the size of the cache and the decision to empty it, and for the hourly
//! integrity pass (#300) the arguments of `npm cache verify` and the Cargo and Composer eviction
//! decisions ([`cargo`], [`composer`]). The Docker side (adding the arguments to a Start, listing the running runners,
//! emptying the cache, verifying it and deleting its evictions through throwaway containers) is in
//! [`crate::docker`].

pub mod cargo;
pub mod composer;

use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use tokio::sync::{Notify, RwLock, RwLockReadGuard, RwLockWriteGuard, futures::Notified};

/// Where a runner container sees the cache.
const MOUNT_POINT: &str = "/gridops-cache";
/// Where the `npm cache verify` container sees the cache's `npm/` folder.
const NPM_VERIFY_MOUNT_POINT: &str = "/c/npm";
/// The cache's folder in the state directory.
const FOLDER: &str = "package-cache";
/// Composer's cache folder in the cache: its `files/` (dist archives) and `repo/` (repository
/// metadata) are shared. Its `vcs/` (Git mirrors, which Composer updates in place) is not: two jobs
/// updating one mirror at once can fail on Git's ref locks, so it stays in each job's own home.
pub const COMPOSER: &str = "composer";
/// The prefix of a cache moved aside to be emptied, beside [`FOLDER`].
pub(crate) const EMPTYING_PREFIX: &str = "package-cache.emptying-";
/// The limit when `GRIDOPS_AGENT_PACKAGE_CACHE_MAX_GB` is not set.
pub const DEFAULT_MAX_GB: u64 = 30;
/// Bytes in one GB of `GRIDOPS_AGENT_PACKAGE_CACHE_MAX_GB`.
pub const BYTES_PER_GB: u64 = 1024 * 1024 * 1024;
/// The npm settings a runner with the cache gets besides its cache folder (#384). On a lossy
/// link a request that stalls held a job for npm's default 5 minutes before npm asked again
/// (2–23 minute `npm ci` runs on such a host, where a warm cache needs seconds). npm's
/// `fetch-timeout` is an idle timeout (npm 11: `EIDLETIMEOUT` once no byte arrives for that long),
/// so a large download that keeps moving is never cut. A request with no answer for a minute now
/// gives up and is asked for again up to 4 times, 2 s to 20 s apart. A response that goes silent
/// part-way is not asked for again by npm whatever the timeout, so it fails either way, now after
/// a minute rather than 5. On that host a response either paused for at most 3.5 s or never
/// resumed (838 registry requests), so the minute cuts nothing that would have finished. And npm keeps its last 200 debug logs, each request's timing in them, in the cache's
/// `npm/_logs`, so the next stall can be read back (npm keeps 10 by default).
/// How many debug logs npm keeps in the cache's `npm/_logs`, for runners and for the agent's own
/// `npm cache verify`: each npm run rotates that folder down to its own limit, so a verify left
/// at npm's default of 10 would delete the runners' logs.
const NPM_LOGS_MAX: &str = "200";
const NPM_SETTINGS: [(&str, &str); 5] = [
    ("npm_config_fetch_timeout", "60000"),
    ("npm_config_fetch_retries", "4"),
    ("npm_config_fetch_retry_mintimeout", "2000"),
    ("npm_config_fetch_retry_maxtimeout", "20000"),
    ("npm_config_logs_max", NPM_LOGS_MAX),
];

/// Whether `GRIDOPS_AGENT_PACKAGE_CACHE` turns the cache on: only the exact value `on` does.
/// Unset or anything else leaves runner containers exactly as they are without it.
pub fn enabled(value: Option<&str>) -> bool {
    value == Some("on")
}

/// Whether the hourly check empties the cache: only when it holds more than `max_bytes` and
/// `listing` (the output of `docker ps -q` for the agent's runner containers, one id per line)
/// names no running container, so no job loses files mid-use. Blank lines name no container.
pub fn should_empty(used_bytes: u64, max_bytes: u64, listing: &str) -> bool {
    used_bytes > max_bytes && no_runner_running(listing)
}

/// Whether `listing` (the output of `docker ps -q` for the agent's runner containers, one id per
/// line) names no running container. Blank lines name none.
pub fn no_runner_running(listing: &str) -> bool {
    listing.lines().all(|line| line.trim().is_empty())
}

/// The package cache of one agent. Clones share everything: the lock between Start and the
/// hourly check, and the image of the last runner that got the cache.
#[derive(Clone)]
pub struct PackageCache {
    state_dir: PathBuf,
    max_bytes: u64,
    /// Start holds it shared from preparing the folders until its runner runs; the check holds it
    /// exclusively from listing the running runners until the cache is moved aside. So the check
    /// never sees "no runner running" while a runner is being started with the cache.
    lock: Arc<RwLock<()>>,
    /// The image of the last GitHub runner started with the cache: the throwaway container that
    /// empties the cache runs from it, because the files a root job wrote are not the agent's to
    /// delete.
    image: Arc<Mutex<Option<String>>>,
    /// Signalled by every Start before it waits for the lock, so the integrity pass lets go of
    /// the lock for it (#300). It keeps no permit: a Start no pass was listening for is forgotten.
    start: Arc<Notify>,
}

impl PackageCache {
    /// The cache at `<state_dir>/package-cache`, emptied above `max_bytes`. Nothing is created
    /// until [`Self::prepare`].
    pub fn new(state_dir: PathBuf, max_bytes: u64) -> Self {
        Self {
            state_dir,
            max_bytes,
            lock: Arc::new(RwLock::new(())),
            image: Arc::new(Mutex::new(None)),
            start: Arc::new(Notify::new()),
        }
    }

    /// `<state dir>/package-cache`.
    pub fn root(&self) -> PathBuf {
        self.state_dir.join(FOLDER)
    }

    /// The limit above which the hourly check empties the cache.
    pub fn max_bytes(&self) -> u64 {
        self.max_bytes
    }

    /// Creates `package-cache` and its `npm`, `cargo`, `composer`, `composer/files` and
    /// `composer/repo`, each with mode 0755, when they are missing, and keeps what is in them. The
    /// state directory itself is never created: a missing one is `NotFound`, an unwritable one
    /// `PermissionDenied`.
    ///
    /// A `package-cache` owned by another user, which the agent cannot write, is one the Docker
    /// daemon made as root for a container job that mounted it while the cache was off (#391). It
    /// is moved aside to be emptied like a full cache ([`Self::leftovers`]), and made again.
    pub fn prepare(&self) -> io::Result<()> {
        match self.make_folders() {
            Err(error)
                if error.kind() == io::ErrorKind::PermissionDenied && self.root_is_foreign() =>
            {
                let aside = self.aside();
                fs::rename(self.root(), &aside)?;
                tracing::warn!(
                    "Package cache {}: could not be written (made by another user), so it was moved aside to {} to be emptied and made again",
                    self.root().display(),
                    aside.display()
                );
                self.make_folders()
            }
            result => result,
        }
    }

    fn make_folders(&self) -> io::Result<()> {
        let root = self.root();
        let composer = root.join(COMPOSER);
        for folder in [
            root.clone(),
            root.join("npm"),
            root.join("cargo"),
            composer.clone(),
            composer.join("files"),
            composer.join("repo"),
        ] {
            create_folder(&folder)?;
        }
        Ok(())
    }

    /// Whether `package-cache` is a real folder owned by someone other than the owner of the state
    /// directory (the agent): the only case [`Self::prepare`] moves the cache aside for. A folder
    /// inside it that cannot be made is an error, never a reason to drop the whole cache.
    fn root_is_foreign(&self) -> bool {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            match (
                fs::symlink_metadata(self.root()),
                fs::metadata(&self.state_dir),
            ) {
                (Ok(root), Ok(state)) => root.is_dir() && root.uid() != state.uid(),
                _ => false,
            }
        }
        #[cfg(not(unix))]
        {
            false
        }
    }

    /// A new `package-cache.emptying-<id>` beside the cache.
    fn aside(&self) -> PathBuf {
        self.state_dir.join(format!(
            "{EMPTYING_PREFIX}{}",
            uuid::Uuid::new_v4().simple()
        ))
    }

    /// The variables a job gets with the cache, in order: npm's, Cargo's and Composer's folders in
    /// it, `GRIDOPS_HOST_CACHE=on` (a signal for workflows), and npm's network and log settings
    /// ([`NPM_SETTINGS`]). A runner container gets them with `-e`; a container job that opts in
    /// gets them from [`crate::container_job`].
    pub fn job_env(&self) -> Vec<(String, String)> {
        let mut variables = vec![
            ("npm_config_cache".to_owned(), format!("{MOUNT_POINT}/npm")),
            ("CARGO_HOME".to_owned(), format!("{MOUNT_POINT}/cargo")),
            (
                "COMPOSER_CACHE_FILES_DIR".to_owned(),
                format!("{MOUNT_POINT}/{COMPOSER}/files"),
            ),
            (
                "COMPOSER_CACHE_REPO_DIR".to_owned(),
                format!("{MOUNT_POINT}/{COMPOSER}/repo"),
            ),
            ("GRIDOPS_HOST_CACHE".to_owned(), "on".to_owned()),
        ];
        variables.extend(
            NPM_SETTINGS
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned())),
        );
        variables
    }

    /// What `docker create` gives a GitHub runner, as adjacent flag/value pairs: the read-write
    /// bind mount of the cache at `/gridops-cache` (with `--mount`, so the daemon never creates a
    /// missing source as root), then [`Self::job_env`] with `-e`.
    pub fn runner_args(&self) -> Vec<String> {
        let mut args = vec![
            "--mount".into(),
            format!(
                "type=bind,source={},target={MOUNT_POINT}",
                self.root().display()
            ),
        ];
        for (name, value) in self.job_env() {
            args.push("-e".into());
            args.push(format!("{name}={value}"));
        }
        args
    }

    /// What `docker run` gives the `npm cache verify` container, from its mount to its command:
    /// the cache's `npm/` folder bind-mounted read-write (with `--mount`, as for a runner), then
    /// `image`, then the arguments of `npm cache verify` on that folder, with the runners'
    /// `--logs-max` so the verify keeps their debug logs ([`NPM_LOGS_MAX`]). The program (`npm`, as
    /// the entrypoint), the name and the hardening come from the Docker side.
    pub fn npm_verify_args(&self, image: &str) -> Vec<String> {
        vec![
            "--mount".into(),
            format!(
                "type=bind,source={},target={NPM_VERIFY_MOUNT_POINT}",
                self.root().join("npm").display()
            ),
            image.into(),
            "cache".into(),
            "verify".into(),
            "--cache".into(),
            NPM_VERIFY_MOUNT_POINT.into(),
            "--logs-max".into(),
            NPM_LOGS_MAX.into(),
        ]
    }

    /// Start's side of the lock, held until the runner runs. It first signals an integrity pass
    /// that holds the lock (see [`Self::next_start`]), so the Start does not wait for its
    /// `npm cache verify`.
    pub(crate) async fn starting(&self) -> RwLockReadGuard<'_, ()> {
        self.start.notify_waiters();
        self.lock.read().await
    }

    /// Completes at the first Start after it is made: a Start signals with `notify_waiters`, which
    /// wakes every `Notified` made before it, polled or not. Never at a Start before that: the
    /// signal keeps no permit.
    pub(crate) fn next_start(&self) -> Notified<'_> {
        self.start.notified()
    }

    /// The check's side of the lock, held from listing the runners until the cache is moved aside.
    pub(crate) async fn checking(&self) -> RwLockWriteGuard<'_, ()> {
        self.lock.write().await
    }

    /// Remembers the image of a runner started with the cache.
    pub(crate) fn remember_image(&self, image: &str) {
        if let Ok(mut slot) = self.image.lock() {
            *slot = Some(image.to_owned());
        }
    }

    /// The image of the last runner started with the cache, if one was.
    pub(crate) fn image(&self) -> Option<String> {
        self.image.lock().ok().and_then(|slot| slot.clone())
    }

    /// The bytes of the files in the whole cache, walked on a blocking thread. Symlinks are not
    /// followed, and a folder that cannot be read counts as empty.
    pub(crate) async fn used_bytes(&self) -> io::Result<u64> {
        let root = self.root();
        Ok(tokio::task::spawn_blocking(move || used_bytes(&root)).await?)
    }

    /// Moves the cache aside to `package-cache.emptying-<id>` and prepares fresh, empty folders in
    /// its place, answering where it went. The agent owns the state directory, so the rename works
    /// whoever owns what is inside.
    pub(crate) fn move_aside(&self) -> io::Result<PathBuf> {
        let aside = self.aside();
        fs::rename(self.root(), &aside)?;
        self.make_folders()?;
        Ok(aside)
    }

    /// Caches moved aside whose emptying did not finish (a failed throwaway container, an agent
    /// stopped mid-way), to empty again.
    pub(crate) fn leftovers(&self) -> Vec<PathBuf> {
        let Ok(entries) = fs::read_dir(&self.state_dir) else {
            return Vec::new();
        };
        entries
            .flatten()
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .strip_prefix(EMPTYING_PREFIX)
                    .is_some_and(|id| !id.is_empty())
                    && entry.file_type().is_ok_and(|kind| kind.is_dir())
            })
            .map(|entry| entry.path())
            .collect()
    }
}

/// Creates `folder` with mode 0755 (whatever the agent's umask) if it is missing; an existing
/// folder is kept as it is. Its parent is never created.
pub(crate) fn create_folder(folder: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o755);
    }
    match builder.create(folder) {
        Ok(()) => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                fs::set_permissions(folder, fs::Permissions::from_mode(0o755))?;
            }
            Ok(())
        }
        Err(error)
            if error.kind() == io::ErrorKind::AlreadyExists
                && fs::symlink_metadata(folder).is_ok_and(|metadata| metadata.is_dir()) =>
        {
            Ok(())
        }
        Err(error) => Err(error),
    }
}

/// See [`PackageCache::used_bytes`].
fn used_bytes(root: &Path) -> u64 {
    let mut total = 0_u64;
    let mut pending = vec![root.to_path_buf()];
    while let Some(folder) = pending.pop() {
        let Ok(entries) = fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.flatten() {
            // `DirEntry::metadata` does not follow a symlink.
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
