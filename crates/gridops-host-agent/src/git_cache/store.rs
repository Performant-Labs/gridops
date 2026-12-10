//! The mirrors: one bare, shallow repository per GitHub repository, under
//! `<root>/mirrors/github.com/<owner>/<repo>.git`.
//!
//! Each mirror has two locks. A refresh holds its `refresh` mutex, so one
//! runs at a time and concurrent jobs wait for it rather than start their
//! own. Serving and refreshing hold its `access` lock shared, maintenance
//! (`git gc`, eviction) holds it exclusively.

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
    io::AsyncWriteExt as _,
    process::Command,
    sync::{OwnedRwLockReadGuard, RwLock},
};

/// The longest a refresh may take: a first fetch over a slow uplink is long.
const REFRESH_TIMEOUT: Duration = Duration::from_mins(60);
/// The longest any other short git command may take.
const GIT_TIMEOUT: Duration = Duration::from_mins(2);
/// Touched whenever a mirror serves or is refreshed: its last use, for
/// eviction, across restarts.
pub(super) const USED_MARKER: &str = "gridops-used";
/// Where a refresh keeps each commit it fetched.
pub(super) const WANT_REFS: &str = "refs/gridops/want/";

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

/// A mirror's locks.
pub(super) struct Locks {
    refresh: Arc<tokio::sync::Mutex<()>>,
    pub(super) access: Arc<RwLock<()>>,
}

pub(super) struct Store {
    pub(super) root: PathBuf,
    upstream: String,
    upstream_ca: Option<PathBuf>,
    locks: Mutex<HashMap<PathBuf, Arc<Locks>>>,
    /// When each want ref of each mirror was last served or fetched.
    served: Mutex<HashMap<PathBuf, HashMap<String, Instant>>>,
    /// Mirrors refreshed since the last maintenance.
    refreshed: Mutex<HashSet<PathBuf>>,
    /// Want refs the agent has no record of count as served now.
    pub(super) started: Instant,
}

pub(super) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Store {
    pub(super) fn new(root: PathBuf, upstream: String, upstream_ca: Option<PathBuf>) -> Self {
        Self {
            root,
            upstream,
            upstream_ca,
            locks: Mutex::new(HashMap::new()),
            served: Mutex::new(HashMap::new()),
            refreshed: Mutex::new(HashSet::new()),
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
                    })
                }),
        )
    }

    /// Holds `mirror` for serving, once it has every one of `wants`:
    /// refreshed once with `credential` when it lacks some, the refresh
    /// shared with every job that asks meanwhile. `None` when they are still
    /// missing (a failed refresh, say): GitHub's to answer then.
    pub(super) async fn ready(
        self: &Arc<Self>,
        mirror: &Mirror,
        wants: &[String],
        credential: Option<&SecretString>,
    ) -> Option<OwnedRwLockReadGuard<()>> {
        let locks = self.locks(&mirror.path);
        let held = Arc::clone(&locks.access).read_owned().await;
        if self.missing(&mirror.path, wants).await.ok()?.is_empty() {
            return Some(held);
        }
        drop(held);
        // One refresh at a time per repository: a job that comes while one
        // runs waits for it, then finds the objects.
        let refreshing = Arc::clone(&locks.refresh).lock_owned().await;
        let held = Arc::clone(&locks.access).read_owned().await;
        let missing = self.missing(&mirror.path, wants).await.ok()?;
        if missing.is_empty() {
            return Some(held);
        }
        // Its own task, so the jobs waiting on it still get it when the one
        // that started it gives up.
        let task = tokio::spawn({
            let (store, mirror, credential) =
                (Arc::clone(self), mirror.clone(), credential.cloned());
            async move {
                let result = store.refresh(&mirror, &missing, credential.as_ref()).await;
                drop(refreshing);
                (result, held)
            }
        });
        let (result, held) = task.await.ok()?;
        if let Err(error) = result {
            tracing::warn!(
                "Git cache: refreshing {} failed, passing the fetch to GitHub: {error:#}",
                mirror.name()
            );
            return None;
        }
        self.missing(&mirror.path, wants)
            .await
            .ok()?
            .is_empty()
            .then_some(held)
    }

    /// Which of `wants` the mirror at `path` lacks.
    async fn missing(&self, path: &Path, wants: &[String]) -> Result<Vec<String>> {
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
        .await?;
        Ok(output
            .lines()
            .filter_map(|line| line.strip_suffix(" missing"))
            .map(str::to_owned)
            .collect())
    }

    /// Fetches `missing` into the mirror at depth 1, each to its own want
    /// ref, creating the mirror first if need be. The job's header reaches
    /// `git` only through its environment.
    async fn refresh(
        &self,
        mirror: &Mirror,
        missing: &[String],
        credential: Option<&SecretString>,
    ) -> Result<()> {
        let began = Instant::now();
        if !mirror.path.join("HEAD").is_file() {
            self.create(&mirror.path).await?;
        }
        let url = format!("{}/{}/{}.git", self.upstream, mirror.owner, mirror.repo);
        let refspecs: Vec<String> = missing
            .iter()
            .map(|sha| format!("+{sha}:{WANT_REFS}{sha}"))
            .collect();
        let mut args: Vec<&OsStr> = vec![
            "--git-dir".as_ref(),
            mirror.path.as_os_str(),
            "fetch".as_ref(),
            "--quiet".as_ref(),
            "--depth=1".as_ref(),
            "--no-tags".as_ref(),
            url.as_ref(),
        ];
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
        git(&args, &config, None, REFRESH_TIMEOUT).await?;
        let now = Instant::now();
        lock(&self.served)
            .entry(mirror.path.clone())
            .or_default()
            .extend(missing.iter().map(|sha| (sha.clone(), now)));
        lock(&self.refreshed).insert(mirror.path.clone());
        touch(&mirror.path);
        tracing::info!(
            "Git cache: fetched {} commit(s) of {} into its mirror in {:.1}s",
            missing.len(),
            mirror.name(),
            began.elapsed().as_secs_f64()
        );
        Ok(())
    }

    /// A new, empty mirror at `path`, put in place whole.
    async fn create(&self, path: &Path) -> Result<()> {
        let parent = path.parent().context("a mirror has a parent")?;
        tokio::fs::create_dir_all(parent).await?;
        let staging = parent.join(format!(".creating-{}", uuid::Uuid::new_v4()));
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
        // No automatic gc or maintenance (maintenance runs it under the
        // exclusive lock), and any object may be asked for by id, as GitHub
        // allows.
        let mut config = tokio::fs::OpenOptions::new()
            .append(true)
            .open(staging.join("config"))
            .await?;
        config
            .write_all(
                b"[gc]\n\tauto = 0\n[maintenance]\n\tauto = false\n[uploadpack]\n\tallowAnySHA1InWant = true\n",
            )
            .await?;
        config.flush().await?;
        drop(config);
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

    /// Forgets the want refs of `path` that were dropped, or all of them.
    pub(super) fn forget(&self, path: &Path, dropped: Option<&[String]>) {
        let mut served = lock(&self.served);
        match dropped {
            Some(dropped) => {
                if let Some(served) = served.get_mut(path) {
                    for sha in dropped {
                        served.remove(sha);
                    }
                }
            }
            None => {
                served.remove(path);
            }
        }
    }

    /// Whether the mirror at `path` was refreshed since this was last asked.
    pub(super) fn take_refreshed(&self, path: &Path) -> bool {
        lock(&self.refreshed).remove(path)
    }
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

/// `git upload-pack --stateless-rpc` on the mirror at `path`, speaking
/// protocol v2, its request to be written to its stdin.
pub(super) fn upload_pack(path: &Path) -> Command {
    let mut command = command(&[]);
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
