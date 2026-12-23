//! A job's work folder in memory, per pool (#414), with `GRIDOPS_AGENT_WORK_IN_MEMORY`.
//!
//! Only a GitHub runner that shares the Docker socket has its work folder on the host, at
//! `<work root>/<environment>`. For a pool the setting names, that folder is a volume of Docker's
//! `local` driver (`type=tmpfs`, capped), one per runner. The runner gets it at the usual path, and
//! on the host the usual path is a link to the volume's mountpoint, so a container the job starts
//! through the socket finds the same files: the daemon resolves the link. The agent needs no root.
//!
//! **The holder.** Docker unmounts a tmpfs volume, and so empties it, once no running container
//! uses it, and an ephemeral runner exits before its Cleanup. So a second small container of the
//! runner's own image, [`Folder::hold`], keeps the volume mounted from Start to Cleanup. The agent
//! cannot look into a Docker volume; whatever must be done there (owner and mode, the tool cache's
//! mount points, reading its use, copying out what Cleanup harvests) goes through the holder. It
//! carries no runner label, so nothing takes it for a runner.
//!
//! **Disk, never a failed Start.** Whatever stands in the way leads to the folder on disk and one
//! log line. A Start that fails with the volume, at create or at start, is tried once more on disk.
//!
//! **Nothing left.** The volume, the holder and the link of one environment go together
//! ([`remove`]): at Cleanup, after a failed Start, when a Start is dropped part way ([`Folder`]'s
//! drop), and for what a crash left, when the agent starts ([`DockerRuntime::sweep_work_in_memory`]).
//!
//! **Links.** The link is the agent's, in its own folder; a job sees the volume there, not the
//! link. The agent reads the link itself and removes it with `unlink`, and only when it leads to
//! that environment's volume. In the volume every walk is a `find` in the holder, which follows no
//! link and could reach nothing of the host if it did.

use std::{
    collections::HashSet,
    fs,
    io::Read as _,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use gridops_core::fleet::{ids::PreparedEnvironmentId, protocol::agent::PrepareEnvironment};
use uuid::Uuid;

use super::{
    DockerRuntime, MAKE_READABLE, NotLaunched, create_shared_folder, docker, docker_within,
    missing, owned_environments,
};
use crate::{
    activity,
    helper::Bootstrap,
    runner_cache::{RunnerCache, go},
    tree::{children, file_name, open_regular, platform, remove_tree},
};

/// The setting: `<pool>=<cap MiB>[,<pool>=<cap MiB>…]`.
pub const SETTING: &str = "GRIDOPS_AGENT_WORK_IN_MEMORY";
/// What the work folder and an in-memory `/tmp` (#394) must leave a runner's processes of its
/// memory limit. The largest use seen was 1,352 MiB.
const PROCESSES_MIB: u64 = 1536;
/// What must stay available on the host beside a runner's whole limit, because it comes on top of
/// it: the runner's test database in memory (1,280 MiB) and the Git cache's memory (1 GiB, #406).
const RESERVE_MIB: u64 = 1280 + 1024;
/// A job that used more of its folder than this is warned of, before one fails.
const WARN_OVER_PERCENT: u64 = 80;
/// Where a runner's container leaves the most memory it ever used, in its runner root (#418).
const MEMORY_PEAK_FILE: &str = ".gridops-memory-peak";
/// The volume's labels: the work root of the agent that made it (two agents may share a daemon),
/// and its runner's environment. Not the runner label, which the caches' passes look for.
const ROOT_LABEL: &str = "io.gridops.fleet.work-root";
const ENVIRONMENT_LABEL: &str = "io.gridops.fleet.work-environment";
/// Where the holder sees the volume, and the runner root, whose owner and mode the volume takes.
const VOLUME_IN_HOLDER: &str = "/gridops-work";
const LIKE_IN_HOLDER: &str = "/gridops-like";
/// Where the holder collects the files that name Go versions.
const GO_FILES_IN_HOLDER: &str = "/gridops-go";
/// How long one small command in the holder may take.
const EXEC_LIMIT: Duration = Duration::from_secs(60);
/// How long the sweep may keep the agent from starting.
const SWEEP_LIMIT: Duration = Duration::from_secs(60);

/// Gives the empty volume the owner and mode of `$1`, a folder the agent makes just as it makes a
/// work folder on disk.
const LIKE_ON_DISK: &str = r#"[ -z "$(ls -A "$2")" ] || { echo "the volume is not empty" >&2; exit 1; }
chown "$(stat -c %u:%g "$1")" "$2" && chmod "$(stat -c %a "$1")" "$2""#;
/// Makes each folder after `$1` with the owner of `$1` and mode 0777, as
/// [`crate::tree::shared_folder`] does on disk.
const MAKE_FOLDERS: &str = r#"set -e
owner=$(stat -c %u:%g "$1"); shift
for folder do mkdir -p "$folder"; chown "$owner" "$folder"; chmod 0777 "$folder"; done"#;
/// Lists the markers of the finished tools in the tool cache `$1`, following no link.
const LIST_TOOLS: &str = r#"[ -d "$1" ] && [ ! -L "$1" ] || exit 0
exec find "$1" -mindepth 3 -maxdepth 3 -type f -name '*.complete'"#;
/// After [`MAKE_READABLE`]: lets the agent, which owns the copy, write into each folder of it.
const MAKE_WRITABLE: &str = r#"find "$1" -type d ! -perm -0200 -exec chmod u+w {} +"#;
/// Copies what [`go::requested_specs`] reads of the work folder `$1` to the same place under `$2`:
/// at most `$3` files, `$4` bytes of each. `find` follows no link, so the copy holds none.
const COLLECT_GO_FILES: &str = r#"mkdir -p "$2" && cd "$1" || exit 1
{
  find . -mindepth 3 -maxdepth 3 -type f -name go.mod ! -path './_*'
  find . -mindepth 5 -maxdepth 5 -type f -path './*/*/.github/workflows/*' \( -iname '*.yml' -o -iname '*.yaml' \) ! -path './_*'
} | head -n "$3" | while IFS= read -r file; do
  mkdir -p "$2/${file%/*}" && head -c "$4" "$file" > "$2/$file"
done"#;

/// The part of a runner's script that records the memory peak of its container, in bytes, in
/// [`MEMORY_PEAK_FILE`] as the script exits (#418): the container's cgroup, and the peak with it,
/// is gone before Cleanup. Whatever fails is ignored, so it never changes how the script exits. The
/// folder is the job's too: what it left at that path is removed, not written through, and a pipe it
/// puts there meanwhile holds the exit up for 5 seconds at most.
pub(super) fn record_memory_peak() -> String {
    format!(
        r#"gridops_record_memory_peak() {{
  {{
    umask 022
    gridops_cgroup=$(grep '^0::' /proc/self/cgroup) &&
      IFS= read -r gridops_memory_peak < "/sys/fs/cgroup${{gridops_cgroup#0::}}/memory.peak" &&
      rm -f "$GRIDOPS_RUNNER_ROOT/{MEMORY_PEAK_FILE}" &&
      timeout -s KILL 5 bash -c 'printf "%s\n" "$1" > "$2"' _ \
        "$gridops_memory_peak" "$GRIDOPS_RUNNER_ROOT/{MEMORY_PEAK_FILE}"
  }} 2>/dev/null || true
}}
trap gridops_record_memory_peak EXIT
"#
    )
}

/// The bytes a runner's script recorded ([`record_memory_peak`]) in `runner_root`; `None` when
/// there is no such figure. The folder was the job's to write to, so a link is not followed, and
/// what is not a regular file is not read and never waited on.
fn memory_peak(runner_root: &Path) -> Option<u64> {
    let path = runner_root.join(MEMORY_PEAK_FILE);
    let checked = fs::symlink_metadata(&path).ok()?;
    if !checked.is_file() {
        return None;
    }
    let mut recorded = String::new();
    open_regular(&path, Some(&checked))?
        .take(64)
        .read_to_string(&mut recorded)
        .ok()?;
    let digits = recorded.trim_end_matches('\n');
    digits
        .bytes()
        .all(|byte| byte.is_ascii_digit())
        .then(|| digits.parse().ok())
        .flatten()
}

/// The name of the volume, and of the holder, of `environment`.
fn name_of(environment: PreparedEnvironmentId) -> String {
    format!("gridops-work-{environment}")
}

// ---------------------------------------------------------------------------------------------
// The setting and who gets it
// ---------------------------------------------------------------------------------------------

/// What an entry of the setting says of a pool.
#[derive(Clone, Copy)]
enum Entry {
    Cap(u64),
    Refused,
}

/// Which pools keep their work folders in memory, and the memory promised to runners that are
/// starting.
pub(super) struct WorkInMemory {
    /// `None` when the setting is missing or empty: the feature is off, and says nothing.
    pools: Option<Vec<(String, Entry)>>,
    /// The host's available memory in MiB.
    available: Box<dyn Fn() -> Option<u64> + Send + Sync>,
    held: Arc<Mutex<u64>>,
}

impl WorkInMemory {
    pub(super) fn off() -> Self {
        Self {
            pools: None,
            available: Box::new(crate::probe::memory_available_mib),
            held: Arc::default(),
        }
    }

    /// Decides, before anything is made, whether the runner `bootstrap` registers keeps its work
    /// folder in memory, holding back its whole memory limit if so. Otherwise logs why not, unless
    /// the feature is off.
    pub(super) fn admit(
        &self,
        bootstrap: &Bootstrap,
        prepared: &PrepareEnvironment,
    ) -> Option<Admission> {
        let pools = self.pools.as_ref()?;
        let Some(activity::Runner { name, .. }) = activity::runner(bootstrap) else {
            tracing::warn!(
                "The work folder of a runner is on disk: its registration names no runner, so its pool is unknown"
            );
            return None;
        };
        let Some(pool) = pool_of(&name) else {
            tracing::warn!(
                "The work folder of runner {name} is on disk: its name is not <pool>-<8 lowercase hex digits>, so its pool is unknown"
            );
            return None;
        };
        let cap_mib = match pools.iter().find(|(listed, _)| listed == pool) {
            Some((_, Entry::Cap(cap_mib))) => *cap_mib,
            Some((_, Entry::Refused)) => {
                tracing::warn!(
                    "The work folder of runner {name} is on disk: {SETTING} has no usable entry for its pool {pool}"
                );
                return None;
            }
            None => {
                tracing::info!(
                    "The work folder of runner {name} is on disk: {SETTING} does not list its pool {pool}"
                );
                return None;
            }
        };
        let limit_mib = prepared.resource_request.memory_mib();
        let tmp_mib = prepared.configuration.in_memory_tmp_mib.unwrap_or(0);
        match fits(limit_mib, cap_mib, tmp_mib).and_then(|()| self.hold(limit_mib)) {
            Ok(hold) => Some(Admission {
                runner: name,
                cap_mib,
                limit_mib,
                _hold: hold,
            }),
            Err(reason) => {
                on_disk(&name, &reason);
                None
            }
        }
    }

    /// Holds back `limit_mib` when the host has it available beside the reserve and what runners
    /// that are still starting hold. Reading and holding are one step, so two runners never both
    /// count on the same memory.
    fn hold(&self, limit_mib: u64) -> Result<Hold, String> {
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(available) = (self.available)() else {
            return Err("the host's available memory is unknown".to_owned());
        };
        let needed = limit_mib.saturating_add(RESERVE_MIB);
        if available.saturating_sub(*held) < needed {
            return Err(format!(
                "the host has {available} MiB of memory available, of which {held} MiB are held for runners that are starting, and {needed} MiB are needed: the runner's limit of {limit_mib} MiB and a reserve of {RESERVE_MIB} MiB"
            ));
        }
        *held = held.saturating_add(limit_mib);
        Ok(Hold {
            held: Arc::clone(&self.held),
            mib: limit_mib,
        })
    }
}

/// Whether the caps leave the processes enough of the runner's memory limit.
fn fits(limit_mib: u64, cap_mib: u64, tmp_mib: u64) -> Result<(), String> {
    let taken = cap_mib.saturating_add(tmp_mib);
    if limit_mib.saturating_sub(taken) >= PROCESSES_MIB {
        return Ok(());
    }
    Err(format!(
        "its cap of {cap_mib} MiB and {tmp_mib} MiB of /tmp in memory do not leave the processes {PROCESSES_MIB} MiB of the runner's memory limit of {limit_mib} MiB"
    ))
}

/// The pool in a runner's name. The server names every runner `<pool>-<8 lowercase hex digits>`;
/// exactly one such suffix is taken off, and the caller compares the whole rest.
fn pool_of(runner: &str) -> Option<&str> {
    let (pool, suffix) = runner.rsplit_once('-')?;
    (suffix.len() == 8
        && suffix
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')))
    .then_some(pool)
}

/// Reads the setting, logging one line per refused entry. A bad entry turns off its own pool
/// only; a pool named more than once is refused altogether. `None` when it names nothing.
fn parse_setting(setting: &str) -> Option<Vec<(String, Entry)>> {
    let mut named: Vec<(&str, Vec<&str>)> = Vec::new();
    for entry in setting.split(',').map(str::trim) {
        if entry.is_empty() {
            continue;
        }
        let pool = entry.split_once('=').map_or(entry, |(pool, _)| pool);
        match named.iter_mut().find(|(known, _)| *known == pool) {
            Some((_, entries)) => entries.push(entry),
            None => named.push((pool, vec![entry])),
        }
    }
    let pools: Vec<(String, Entry)> = named
        .into_iter()
        .map(|(pool, entries)| {
            let read = match entries[..] {
                [entry] => read_entry(entry),
                _ => Err("the pool is named more than once"),
            };
            let entry = read.map_or_else(
                |why| {
                    tracing::warn!(
                        "{SETTING}: {:?} is refused, so that pool stays on the host's disk: {why}",
                        entries.join(",")
                    );
                    Entry::Refused
                },
                Entry::Cap,
            );
            (pool.to_owned(), entry)
        })
        .collect();
    (!pools.is_empty()).then_some(pools)
}

fn read_entry(entry: &str) -> Result<u64, &'static str> {
    let (pool, cap) = entry
        .split_once('=')
        .ok_or("it is not <pool>=<cap in MiB>")?;
    if !gridops_core::models::valid_pool_name(pool) {
        return Err("no pool can have that name");
    }
    cap.bytes()
        .all(|byte| byte.is_ascii_digit())
        .then(|| cap.parse().ok())
        .flatten()
        .filter(|cap| *cap > 0)
        .ok_or("the cap is not a whole number of MiB above 0")
}

/// The one line for an obstacle.
fn on_disk(runner: &str, reason: &str) {
    tracing::warn!(
        "The work folder of runner {runner} is on disk, not in memory: {}",
        reason.replace('\n', " ")
    );
}

/// Memory held back for a runner until this drops.
struct Hold {
    held: Arc<Mutex<u64>>,
    mib: u64,
}

impl Drop for Hold {
    fn drop(&mut self) {
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        *held = held.saturating_sub(self.mib);
    }
}

/// A runner that is to keep its work folder in memory. Its memory is held back while this lives:
/// until its container has started, or its Start failed or went on on disk.
pub(super) struct Admission {
    runner: String,
    cap_mib: u64,
    limit_mib: u64,
    _hold: Hold,
}

impl Admission {
    /// `docker create`'s part beside the mount: no swap, which is on the drive the folder is kept
    /// off. It is off when it equals `--memory`.
    pub(super) fn swap_args(&self) -> [String; 2] {
        ["--memory-swap".into(), format!("{}m", self.limit_mib)]
    }

    /// Gives the memory back and logs why the folder is on disk after all.
    pub(super) fn give_up(self, reason: &str) {
        on_disk(&self.runner, reason);
    }
}

// ---------------------------------------------------------------------------------------------
// One runner's folder
// ---------------------------------------------------------------------------------------------

/// One runner's folder in memory: the volume, its holder and the link. Dropped without
/// [`Self::keep`] or [`Self::discard`] (the Start's future was dropped), it is removed in the
/// background, unless the runner's container exists: that one's Cleanup removes it.
pub(super) struct Folder {
    name: String,
    runner: String,
    link: PathBuf,
    /// What this attempt made itself, and so may remove: the volume (and with it the holder, which
    /// cannot outlive the volume it mounts) and the link.
    made: Made,
    armed: bool,
}

#[derive(Clone, Copy, Default)]
struct Made {
    volume: bool,
    link: bool,
}

/// What a look for a runner's container found.
enum RunnerState {
    There,
    Missing,
    Unknown(String),
}

impl Folder {
    fn new(environment: PreparedEnvironmentId, work_root: &Path) -> Self {
        Self {
            name: name_of(environment),
            runner: format!("gridops-{environment}"),
            link: work_root.join(environment.to_string()),
            made: Made::default(),
            armed: true,
        }
    }

    /// The whole folder of a runner that is being cleaned up, or that no runner has any more: all
    /// of it is the agent's to remove.
    fn existing(environment: PreparedEnvironmentId, work_root: &Path) -> Self {
        let mut folder = Self::new(environment, work_root);
        folder.made = Made {
            volume: true,
            link: true,
        };
        folder
    }

    /// Makes the volume, the link and the holder. `like` is the runner's root, whose owner and
    /// mode the volume takes. On a failure it removes only what it made itself. What is already
    /// there under the same names is an earlier attempt's only when the runner's container is
    /// certainly missing: then it is removed first, as that attempt would have. Otherwise it may
    /// be a live runner's (a repeated Start whose first look for the container got no answer), and
    /// it is left as it is and the folder goes on disk.
    pub(super) async fn make(
        environment: PreparedEnvironmentId,
        work_root: &Path,
        admission: &Admission,
        image: &str,
        like: &Path,
    ) -> Result<Self, NotLaunched> {
        let mut folder = Self::new(environment, work_root);
        if let Err(reason) = folder.clear_earlier_attempt().await {
            // Nothing of this attempt exists, so its drop has nothing to remove.
            folder.armed = false;
            return Err(NotLaunched::Failed(reason));
        }
        let made = async {
            folder
                .create_volume(environment, work_root, admission.cap_mib)
                .await?;
            folder.made.volume = true;
            folder.make_link(work_root).await?;
            folder.made.link = true;
            folder.hold(image, like).await
        }
        .await;
        match made {
            Ok(()) => Ok(folder),
            Err(reason) => {
                folder.discard().await;
                Err(NotLaunched::Failed(reason))
            }
        }
    }

    /// Clears the way for this attempt: nothing under its names, or only what an earlier attempt
    /// left of a runner whose container is certainly missing, which it removes. Anything else
    /// there is refused and left alone: an entry at the usual path that is not a link to this
    /// volume, or a volume or link while the runner's container is there or its state unknown.
    async fn clear_earlier_attempt(&self) -> Result<(), String> {
        let volume = volume_there(&self.name).await?;
        let entry = fs::symlink_metadata(&self.link).is_ok();
        if !volume && !entry {
            return Ok(());
        }
        let link = self.link.display();
        if entry && !links_to(&self.link, &self.name) {
            return Err(format!(
                "{link} is already there and is not a link to the volume {}; it is left as it is",
                self.name
            ));
        }
        match runner_state(&self.runner).await {
            RunnerState::Missing => {}
            RunnerState::There => {
                return Err(format!(
                    "the runner's container {} is there, so the volume and link it uses are left as they are",
                    self.runner
                ));
            }
            RunnerState::Unknown(error) => {
                return Err(format!(
                    "Docker did not say whether the runner's container {} is there, so the volume and link already there are left as they are: {error}",
                    self.runner
                ));
            }
        }
        remove(&self.name, &self.link).await;
        if volume_there(&self.name).await.unwrap_or(true)
            || fs::symlink_metadata(&self.link).is_ok()
        {
            return Err(format!(
                "what an earlier attempt left of the volume {} or the link {link} could not be removed",
                self.name
            ));
        }
        Ok(())
    }

    async fn create_volume(
        &self,
        environment: PreparedEnvironmentId,
        work_root: &Path,
        cap_mib: u64,
    ) -> Result<(), String> {
        docker(&[
            "volume",
            "create",
            "--driver",
            "local",
            "--opt",
            "type=tmpfs",
            "--opt",
            "device=tmpfs",
            "--opt",
            &format!("o=size={cap_mib}m"),
            "--label",
            &format!("{ROOT_LABEL}={}", work_root.display()),
            "--label",
            &format!("{ENVIRONMENT_LABEL}={environment}"),
            &self.name,
        ])
        .await
        .map(|_| ())
        .map_err(|error| format!("the volume could not be made: {error:#}"))
    }

    /// Makes the usual path a link to where Docker says it mounts the volume. It never replaces
    /// what is there.
    async fn make_link(&self, work_root: &Path) -> Result<(), String> {
        let mountpoint = docker(&[
            "volume",
            "inspect",
            "-f",
            "{{.Mountpoint}}",
            self.name.as_str(),
        ])
        .await
        .map_err(|error| format!("Docker did not say the volume's mountpoint: {error:#}"))?;
        let target = Path::new(&mountpoint);
        if !target.is_absolute() || !names(target, &self.name) {
            return Err(format!(
                "Docker gave the volume the mountpoint {mountpoint:?}, which is not a folder of its own"
            ));
        }
        create_shared_folder(work_root, work_root)
            .and_then(|()| platform::symlink(target, &self.link))
            .map_err(|error| {
                format!(
                    "the link {} to the volume could not be made: {error}",
                    self.link.display()
                )
            })
    }

    /// Starts the holder and gives the volume the owner and mode of a work folder on disk.
    async fn hold(&self, image: &str, like: &Path) -> Result<(), String> {
        let volume = format!(
            "type=volume,src={},dst={VOLUME_IN_HOLDER},volume-nocopy",
            self.name
        );
        let like = format!(
            "type=bind,src={},dst={LIKE_IN_HOLDER},readonly",
            like.display()
        );
        docker(&[
            "run",
            "--detach",
            "--name",
            &self.name,
            "--pull=never",
            "--network",
            "none",
            "--user",
            "0",
            "--init",
            "--no-healthcheck",
            "--cap-drop",
            "ALL",
            "--cap-add",
            "CHOWN",
            "--cap-add",
            "DAC_OVERRIDE",
            "--cap-add",
            "FOWNER",
            "--security-opt",
            "no-new-privileges",
            "--memory",
            "128m",
            "--memory-swap",
            "128m",
            "--pids-limit",
            "64",
            "--mount",
            &volume,
            "--mount",
            &like,
            "--entrypoint",
            "sleep",
            image,
            "infinity",
        ])
        .await
        .map_err(|error| format!("the volume could not be mounted: {error:#}"))?;
        self.exec(LIKE_ON_DISK, &[LIKE_IN_HOLDER, VOLUME_IN_HOLDER])
            .await
            .map(|_| ())
            .map_err(|error| format!("the volume could not be set up: {error:#}"))
    }

    /// Runs `script` as the holder's root with `args` as `$1`, `$2`….
    async fn exec(&self, script: &str, args: &[&str]) -> anyhow::Result<String> {
        let mut command = vec!["exec", &self.name, "/bin/sh", "-c", script, "sh"];
        command.extend(args);
        docker_within(EXEC_LIMIT, &command).await
    }

    /// The runner's mount of the volume at the usual path, as `docker create` takes it. Docker
    /// copies nothing of the image into it.
    pub(super) fn mount(&self) -> [String; 2] {
        [
            "--mount".into(),
            format!(
                "type=volume,src={},dst={},volume-nocopy",
                self.name,
                self.link.display()
            ),
        ]
    }

    /// Makes `folders`, given by their usual paths, in the volume: the mount points of the runner
    /// cache's tools, which the agent makes itself on disk. A container job, which does not have
    /// the runner's own mounts, finds them empty and writable, as on disk.
    pub(super) async fn make_folders(&self, folders: &[PathBuf]) -> Result<(), NotLaunched> {
        let folders: Vec<String> = folders
            .iter()
            .filter_map(|folder| folder.strip_prefix(&self.link).ok())
            .map(|folder| format!("{VOLUME_IN_HOLDER}/{}", folder.display()))
            .collect();
        let mut args = vec![LIKE_IN_HOLDER];
        args.extend(folders.iter().map(String::as_str));
        self.exec(MAKE_FOLDERS, &args)
            .await
            .map(|_| ())
            .map_err(|error| {
                NotLaunched::Failed(format!(
                    "the tool cache's mount points could not be made in the volume: {error:#}"
                ))
            })
    }

    /// The runner has started: its Cleanup removes the folder.
    pub(super) fn keep(mut self) {
        self.armed = false;
    }

    /// Removes what this attempt made of the holder, the volume and the link.
    pub(super) async fn discard(mut self) {
        remove_made(&self.name, &self.link, self.made).await;
        self.armed = false;
    }

    /// Removes the runner's container too, for a Start that failed with this folder: only a
    /// container of the runner's name that mounts this attempt's own volume, which no other
    /// attempt's container can.
    pub(super) async fn discard_with_runner(self) {
        if self.made.volume {
            let ours = docker(&[
                "ps",
                "-aq",
                "--filter",
                &format!("name=^/{}$", self.runner),
                "--filter",
                &format!("volume={}", self.name),
            ])
            .await
            .unwrap_or_default();
            for id in ours.split_whitespace() {
                // `-v`: the anonymous overlay volumes of the tool store's units go with it (#377).
                let _ = docker(&["rm", "-f", "-v", id]).await;
            }
        }
        self.discard().await;
    }

    /// Logs once how much of the folder the job used, with its cap, and the memory peak of the
    /// runner, whose root is `runner_root`. Warns when either is over [`WARN_OVER_PERCENT`] of the
    /// cap.
    ///
    /// The first is what the folder holds now that the job has ended. The most it ever held would
    /// take polling: the kernel keeps no peak of a tmpfs. The runner's memory peak (#418) stands in
    /// for it. It counts what the runner and its steps wrote to the folder, but also their
    /// processes, page cache and in-memory `/tmp`, and not what other containers wrote there. So the
    /// line never calls it the folder's use.
    pub(super) async fn log_use(&self, runner_root: &Path) {
        let used = docker_within(
            EXEC_LIMIT,
            &["exec", &self.name, "df", "-Pk", VOLUME_IN_HOLDER],
        )
        .await
        .ok()
        .and_then(|output| used_and_size(&output));
        let runner = &self.runner;
        // In KiB, as `df` gives the folder's.
        let peak = memory_peak(runner_root).map(|bytes| bytes / 1024);
        let peaked = peak.map(|peak| {
            format!(
                "its runner's memory peaked at {} MiB (its processes, page cache, /tmp and the folder together)",
                mib(peak)
            )
        });
        let Some((used, size)) = used else {
            tracing::info!(
                "Could not read how much of its work folder in memory the job in {runner} used{}",
                peaked
                    .map(|peaked| format!("; {peaked}"))
                    .unwrap_or_default()
            );
            return;
        };
        let near_cap = |kib: u64| kib * 100 > size * WARN_OVER_PERCENT;
        let peaked =
            peaked.unwrap_or_else(|| "its runner's memory peak could not be read".to_owned());
        let (used_mib, cap_mib) = (mib(used), mib(size));
        if near_cap(used) {
            tracing::warn!(
                "The job in {runner} ended with {used_mib} MiB in its work folder in memory, over {WARN_OVER_PERCENT}% of its cap of {cap_mib} MiB; {peaked}. A job that outgrows the cap fails, so raise it or take the pool out of {SETTING}"
            );
        } else if peak.is_some_and(near_cap) {
            tracing::warn!(
                "The job in {runner} ended with {used_mib} MiB in its work folder in memory, of a cap of {cap_mib} MiB; {peaked}. That is over {WARN_OVER_PERCENT}% of the cap, so the folder may have come near it, and a job that outgrows the cap fails: raise it or take the pool out of {SETTING}"
            );
        } else {
            tracing::info!(
                "The job in {runner} ended with {used_mib} MiB in its work folder in memory, of a cap of {cap_mib} MiB; {peaked}"
            );
        }
    }

    /// Copies out what Cleanup reads of a work folder, into a staging folder of `cache`: the
    /// finished tools the store lacks, and the files that name Go versions. The harvest and the Go
    /// read then run on the copy, which no process of the job can change. A failure is logged and
    /// leaves that part out.
    pub(super) async fn copy_out(&self, cache: &RunnerCache) -> Option<CopiedWork> {
        let folder = match cache.new_staging("work") {
            Ok(folder) => folder,
            Err(error) => {
                tracing::warn!(
                    "Runner cache: could not stage the work folder of {}: {error}",
                    self.runner
                );
                return None;
            }
        };
        let tool_cache = self.copy_tools(cache, &folder.join("_tool")).await;
        let work = if cache.reads_go_versions() {
            self.copy_go_files(&folder.join("work")).await
        } else {
            None
        };
        if tool_cache.is_none() && work.is_none() {
            let _ = remove_tree(&folder).await;
            return None;
        }
        Some(CopiedWork {
            folder,
            tool_cache,
            work,
        })
    }

    async fn copy_tools(&self, cache: &RunnerCache, copy: &Path) -> Option<PathBuf> {
        let source = format!("{VOLUME_IN_HOLDER}/_tool");
        let failed = |what: &str, error: &dyn std::fmt::Display| {
            tracing::warn!(
                "Runner cache: could not {what} the tool cache in memory of {}: {error}",
                self.runner
            );
        };
        let listing = match self.exec(LIST_TOOLS, &[&source]).await {
            Ok(listing) => listing,
            Err(error) => {
                failed("list", &format!("{error:#}"));
                return None;
            }
        };
        let tools = cache.tools_to_harvest(listing.lines().filter_map(|marker| {
            marker
                .strip_prefix(&source)
                .and_then(|marker| marker.strip_prefix('/'))
        }));
        if tools.is_empty() {
            return None;
        }
        let modes = format!("{MAKE_READABLE}\n{MAKE_WRITABLE}");
        if let Err(error) = self.exec(&modes, &[&source]).await {
            failed("make readable", &format!("{error:#}"));
        }
        for tool in tools {
            let version = copy.join(&tool.tool).join(&tool.version);
            let copied = async {
                fs::create_dir_all(&version)?;
                docker(&[
                    "cp",
                    &format!(
                        "{}:{source}/{}/{}/{}",
                        self.name, tool.tool, tool.version, tool.arch
                    ),
                    &version.join(&tool.arch).display().to_string(),
                ])
                .await?;
                // Last, so a copy cut short is never taken for a finished tool.
                fs::write(version.join(tool.marker()), "")?;
                anyhow::Ok(())
            };
            if let Err(error) = copied.await {
                let what = format!(
                    "copy the tool {}/{}/{} out of",
                    tool.tool, tool.version, tool.arch
                );
                failed(&what, &format!("{error:#}"));
            }
        }
        Some(copy.to_path_buf())
    }

    async fn copy_go_files(&self, copy: &Path) -> Option<PathBuf> {
        let collected = async {
            self.exec(
                COLLECT_GO_FILES,
                &[
                    VOLUME_IN_HOLDER,
                    GO_FILES_IN_HOLDER,
                    &go::MAX_FILES.to_string(),
                    &go::MAX_FILE_BYTES.to_string(),
                ],
            )
            .await?;
            docker(&[
                "cp",
                &format!("{}:{GO_FILES_IN_HOLDER}", self.name),
                &copy.display().to_string(),
            ])
            .await
        };
        match collected.await {
            Ok(_) => Some(copy.to_path_buf()),
            Err(error) => {
                tracing::warn!(
                    "Runner cache: could not read the Go versions the job in {} asked for: {error:#}",
                    self.runner
                );
                None
            }
        }
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        // Without a runtime the agent is ending: its next start sweeps.
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let made = self.made;
        if !made.volume && !made.link {
            return;
        }
        let (name, runner, link) = (
            std::mem::take(&mut self.name),
            std::mem::take(&mut self.runner),
            std::mem::take(&mut self.link),
        );
        runtime.spawn(async move {
            if matches!(runner_state(&runner).await, RunnerState::Missing) {
                remove_made(&name, &link, made).await;
            }
        });
    }
}

/// A copy of what Cleanup reads of a work folder in memory, under `folder`.
pub(super) struct CopiedWork {
    pub(super) folder: PathBuf,
    pub(super) tool_cache: Option<PathBuf>,
    pub(super) work: Option<PathBuf>,
}

/// `kib` in MiB, rounded.
const fn mib(kib: u64) -> u64 {
    (kib + 512) / 1024
}

/// The used and the total KiB in `df -Pk`'s answer for one file system.
fn used_and_size(df: &str) -> Option<(u64, u64)> {
    let mut fields = df.lines().last()?.split_whitespace().skip(1);
    let size = fields.next()?.parse().ok()?;
    let used = fields.next()?.parse().ok()?;
    Some((used, size))
}

/// Whether `target` is, or is in, the folder Docker keeps the volume `name` in.
fn names(target: &Path, name: &str) -> bool {
    target
        .components()
        .any(|component| component.as_os_str() == name)
}

/// Whether `path` itself is a link to the volume `name`.
fn links_to(path: &Path, name: &str) -> bool {
    fs::read_link(path).is_ok_and(|target| names(&target, name))
}

/// Whether the volume `name` is there; an error when Docker does not say.
async fn volume_there(name: &str) -> Result<bool, String> {
    docker(&["volume", "ls", "-q", "--filter", &format!("name={name}")])
        .await
        .map(|listing| listing.lines().any(|line| line.trim() == name))
        .map_err(|error| {
            format!("Docker did not say whether the volume {name} is already there: {error:#}")
        })
}

/// Whether the runner's container `runner` is there, as far as Docker says.
async fn runner_state(runner: &str) -> RunnerState {
    match docker(&["inspect", "-f", "{{.Id}}", runner]).await {
        Ok(_) => RunnerState::There,
        Err(error) if missing(&error) => RunnerState::Missing,
        Err(error) => RunnerState::Unknown(format!("{error:#}")),
    }
}

/// [`remove`] of only what one attempt `made`.
async fn remove_made(name: &str, link: &Path, made: Made) {
    if made.volume {
        remove_volume(name).await;
    }
    if made.link {
        remove_link(link, name);
    }
}

/// Removes the holder and the volume `name`, and `link` when it leads to that volume. What is
/// already gone is no error; what cannot be removed is logged, and is left to the sweep at the
/// agent's next start.
async fn remove(name: &str, link: &Path) {
    remove_volume(name).await;
    remove_link(link, name);
}

/// Removes the holder and the volume `name`.
async fn remove_volume(name: &str) {
    if let Err(error) = docker(&["rm", "-f", "-v", name]).await
        && !missing(&error)
    {
        tracing::warn!("Could not remove the container {name}: {error:#}");
    }
    if let Err(error) = docker(&["volume", "rm", name]).await
        && !missing(&error)
    {
        tracing::warn!(
            "Could not remove the volume {name}, a work folder in memory; the agent tries again when it next starts: {error:#}"
        );
    }
}

/// Removes `link` when it leads to the volume `name`.
fn remove_link(link: &Path, name: &str) {
    if links_to(link, name)
        && let Err(error) = fs::remove_file(link)
    {
        tracing::warn!("Could not remove the link {}: {error}", link.display());
    }
}

// ---------------------------------------------------------------------------------------------
// The runtime
// ---------------------------------------------------------------------------------------------

impl DockerRuntime {
    /// Keeps the work folders of the pools `setting` names in memory: the value of
    /// `GRIDOPS_AGENT_WORK_IN_MEMORY`, `<pool>=<cap MiB>[,<pool>=<cap MiB>…]`. Logs one line for
    /// each entry it refuses.
    #[must_use]
    pub fn with_work_in_memory(mut self, setting: &str) -> Self {
        self.work_in_memory.pools = parse_setting(setting);
        let on: Vec<String> = self
            .work_in_memory
            .pools
            .iter()
            .flatten()
            .filter_map(|(pool, entry)| match entry {
                Entry::Cap(cap_mib) => Some(format!("{pool} ({cap_mib} MiB)")),
                Entry::Refused => None,
            })
            .collect();
        if !on.is_empty() {
            tracing::info!(
                "Work folders in memory for the runners of: {}",
                on.join(", ")
            );
        }
        self
    }

    /// Where the host's available memory, in MiB, is read, instead of `/proc/meminfo`. For tests.
    #[must_use]
    pub fn with_available_memory(
        mut self,
        read: impl Fn() -> Option<u64> + Send + Sync + 'static,
    ) -> Self {
        self.work_in_memory.available = Box::new(read);
        self
    }

    /// Removes the work folders in memory, and the links to them, that a crash left: those of this
    /// agent's work root whose runner has no container in any state (one that ended still waits
    /// for its Cleanup). `main.rs` runs it before the first command, so no Start is under way,
    /// whether or not the setting is there. It never stops the agent.
    pub async fn sweep_work_in_memory(&self) {
        let swept = tokio::time::timeout(SWEEP_LIMIT, self.sweep()).await;
        let error = match swept {
            Ok(Ok(())) => return,
            Ok(Err(error)) => error,
            Err(error) => error.into(),
        };
        if self.work_in_memory.pools.is_some() {
            tracing::warn!("Could not look for work folders in memory a crash left: {error:#}");
        } else {
            // A machine without Docker, or that never had the setting, has none.
            tracing::debug!("Could not look for work folders in memory a crash left: {error:#}");
        }
    }

    async fn sweep(&self) -> anyhow::Result<()> {
        let root = &self.roots.work;
        // Anyone on the daemon can label a volume, so only an environment id becomes a name.
        let environment = |id: &str| {
            Uuid::parse_str(id.trim())
                .ok()
                .and_then(|id| PreparedEnvironmentId::try_new(id).ok())
        };
        let listing = docker(&[
            "volume",
            "ls",
            "--filter",
            &format!("label={ROOT_LABEL}={}", root.display()),
            "--format",
            &format!("{{{{.Label \"{ENVIRONMENT_LABEL}\"}}}}"),
        ])
        .await?;
        let mut found: HashSet<PreparedEnvironmentId> =
            listing.lines().filter_map(environment).collect();
        found.extend(children(root).iter().filter_map(|path| {
            environment(&file_name(path)?).filter(|id| links_to(path, &name_of(*id)))
        }));
        if found.is_empty() {
            return Ok(());
        }
        let owned = owned_environments().await?;
        for environment in found {
            if !owned.contains(&environment.to_string()) {
                tracing::info!(
                    "Removing the work folder in memory of {environment}, which has no runner"
                );
                Folder::existing(environment, root).discard().await;
            }
        }
        Ok(())
    }

    /// The folder in memory of a runner that is being cleaned up, if it has one: by the link, or
    /// by the volume among its mounts (`mounts`, from [`super::container_mounts`]). The setting
    /// may have been turned off since, so it is not asked.
    pub(super) fn work_folder_in_memory(
        &self,
        environment: Option<PreparedEnvironmentId>,
        mounts: Option<&str>,
    ) -> Option<Folder> {
        let environment = environment?;
        let name = name_of(environment);
        let has = links_to(&self.roots.work.join(environment.to_string()), &name)
            || mounts.is_some_and(|mounts| {
                mounts
                    .lines()
                    .skip(1)
                    .any(|source| names(Path::new(source.trim()), &name))
            });
        has.then(|| Folder::existing(environment, &self.roots.work))
    }
}
